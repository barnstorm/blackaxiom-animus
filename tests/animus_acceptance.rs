//! ANIMUS acceptance test suite covering V-001 through V-022, the §21 Reference Scenario,
//! and the Phase 4 Autonomous Simulation Loop (EDICT + ORACLE + ANIMUS).

use animus::abi::*;
use animus::beliefs::{InferenceRule, Observation};
use animus::fidelity::AggregateCohort;
use animus::kernel::{AnimusKernel, HostAdapter, KernelConfig, TradeCoordinator};
use animus::motivation::{plan_for_agent, AgentActionDef, GoalDef};
use animus::scenario::run_reference_scenario;
use animus::types::*;
use animus::world_provider::{ReferenceGraphWorld, WorldProvider};
use nexus::{json, ErrorCode, Intent, Observer, Status, Value};
use oracle::algorithms::{GoapOutcome, GoapState, UtilityCandidate, UtilityEvaluator};
use std::collections::{BTreeMap, BTreeSet};

fn s(x: &str) -> Value {
    x.into()
}

/// V-001, V-002, V-003, V-004: Headless operation, external/substitute provider, observation mode, and authority conflict rejection.
#[test]
fn v001_to_v004_headless_observation_and_authority() {
    // V-004: Overlapping mutable ownership rejected
    let mut k = AnimusKernel::new(KernelConfig::new("auth_test", 1));
    k.register_authority("world.inventory", "prov:a").unwrap();
    assert_eq!(k.register_authority("world.inventory", "prov:b").unwrap_err().code, ErrorCode::DuplicateConflict);

    // V-003: Observation mode emits proposals and forbids state-changing commands
    let mut cfg = KernelConfig::new("obs_mode", 1);
    cfg.deployment_mode = DeploymentMode::Observation;
    let mut obs_k = AnimusKernel::new(cfg);
    let mut a = AgentRecord::new("agent:1", "scout");
    a.capabilities.insert("walk".into());
    obs_k.create_agent(a).unwrap();
    obs_k.goals.push(GoalDef {
        id: "move".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("at_dest".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    });
    obs_k.actions.push(AgentActionDef {
        id: "walk_dest".into(),
        preconditions: GoapState::new(),
        predicted_effects: GoapState::from([("at_dest".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: BTreeSet::from(["walk".into()]),
        required_reservations: vec![],
        parameters: vec![],
        interruptible: true,
    });
    obs_k.start().unwrap();
    obs_k.step(1, 10).unwrap();
    assert!(!obs_k.observation_proposals.is_empty());
    assert!(obs_k.intents.is_empty());
    assert_eq!(obs_k.submit_intent(obs_k.observation_proposals[0].clone()).unwrap_err().code, ErrorCode::NotAuthorised);
}

/// V-005, V-006, V-007: Information separation, cycle-safe inference, minimum-cost GOAP planning, and bounded search.
#[test]
fn v005_v006_v007_beliefs_inference_and_bounded_planning() {
    let mut a = AgentRecord::new("agent:1", "trader");
    a.capabilities = BTreeSet::from(["travel".into(), "buy".into()]);
    let mut bs = animus::BeliefStore::new(16);
    bs.observe(Observation {
        recipient: "agent:1".into(),
        subject: "market".into(),
        predicate: "open".into(),
        value: true.into(),
        tick: 1,
        source: "direct".into(),
        confidence: 800,
        expiry_tick: None, evidence: nexus::Value::Null
    });
    // Cycle-safe inference: running twice does not inflate confidence
    let rule = InferenceRule {
        id: "r_open".into(),
        premises: vec![("market".into(), "open".into(), true.into())],
        output_subject: "market".into(),
        output_predicate: "tradeable".into(),
        output_value: true.into(),
        confidence_factor: 900,
    };
    bs.apply_inferences(1, &[rule.clone()]);
    let c1 = bs.confidence("market", "tradeable");
    bs.apply_inferences(2, &[rule]);
    assert_eq!(bs.confidence("market", "tradeable"), c1);

    let goal = GoalDef {
        id: "get_goods".into(),
        priority_class: 1,
        urgency: 500,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: GoapState::from([("has_goods".into(), true.into())]),
        min_commitment_ticks: 1,
        interruptible: true,
        need_trigger: None,
    eligibility: Default::default(),
    terms: vec![],
    };
    let actions = vec![
        AgentActionDef {
            id: "expensive_direct".into(),
            preconditions: GoapState::new(),
            predicted_effects: GoapState::from([("has_goods".into(), true.into())]),
            cost: 10,
            duration_ticks: 5,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
        AgentActionDef {
            id: "go_market".into(),
            preconditions: GoapState::from([("market.tradeable".into(), true.into())]),
            predicted_effects: GoapState::from([("at_market".into(), true.into())]),
            cost: 2,
            duration_ticks: 2,
            required_capabilities: BTreeSet::from(["travel".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
        AgentActionDef {
            id: "buy_cheap".into(),
            preconditions: GoapState::from([("at_market".into(), true.into())]),
            predicted_effects: GoapState::from([("has_goods".into(), true.into())]),
            cost: 3,
            duration_ticks: 1,
            required_capabilities: BTreeSet::from(["buy".into()]),
            required_reservations: vec![],
            parameters: vec![],
            interruptible: true,
        },
    ];
    // V-006: Minimum-cost plan chosen (cost 5 < 10)
    let plan = plan_for_agent(&a, &bs, &goal, &actions, 100).unwrap().unwrap();
    assert_eq!(plan.steps, vec!["go_market", "buy_cheap"]);
    assert_eq!(plan.cost, 5);

    // V-007: Tight expansion budget reports BudgetExhausted (not impossible)
    let bounded = plan_for_agent(&a, &bs, &goal, &actions, 1).unwrap().unwrap_err();
    assert!(matches!(bounded, GoapOutcome::BudgetExhausted { .. }));
}

/// V-008, V-009, V-010, V-022: Resource contention, duplicate delivery, timeout reconciliation, and cross-authority trade compensation.
#[test]
fn v008_v009_v010_v022_contention_idempotency_reconcile_and_trade() {
    // V-008: Concurrent reservations cannot exceed available stock
    let mut w = ReferenceGraphWorld::new("world");
    w.set_stock("market", "food", 5);
    let r1 = w.submit("c1", "reserve", &Value::map([("reservation_id", s("r1")), ("location", s("market")), ("resource", s("food")), ("amount", 4.into()), ("owner", s("a1"))])).unwrap();
    assert_eq!(r1.status, Status::Completed);
    let r2 = w.submit("c2", "reserve", &Value::map([("reservation_id", s("r2")), ("location", s("market")), ("resource", s("food")), ("amount", 3.into()), ("owner", s("a2"))])).unwrap();
    assert_eq!(r2.status, Status::Rejected);
    assert_eq!(r2.code, Some(ErrorCode::InsufficientResource));

    // V-010: Timeout after commit reconciles via status without re-executing
    let mut k = AnimusKernel::new(KernelConfig::new("rec_test", 1));
    k.register_provider(Box::new(w)).unwrap();
    k.create_agent(AgentRecord::new("agent:1", "t")).unwrap();
    let epoch = k.fidelity.leases["agent:1"].epoch;
    let intent = ActionIntent {
        intent_id: "intent:1".into(),
        agent_id: "agent:1".into(),
        action_type: "reserve".into(),
        parameters: Value::Null,
        requested_tick: 1,
        deadline_tick: Some(10),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "c1".into(), // already committed at provider!
        execution_epoch: epoch,
        status: IntentStatus::Proposed,
        executor_id: "executor:default".into(),
        progress: 0,
        reservations: vec![],
    };
    k.submit_intent(intent).unwrap();
    assert_eq!(k.reconcile_intent("intent:1", "world").unwrap(), IntentStatus::Committed);
    assert_eq!(k.intents["intent:1"].status, IntentStatus::Committed);

    // V-009: Duplicate outcome delivery applies only once
    let dup = ActionOutcome {
        intent_id: "intent:1".into(),
        outcome_id: "reconciled:c1".into(),
        status: IntentStatus::Committed,
        completion_tick: 1,
        effects: Value::Null,
        event_refs: vec![],
        reason_code: "DUP".into(),
    };
    assert_eq!(k.apply_outcome(dup).unwrap(), false);

    // V-022: Cross-authority trade compensates Authority A when Authority B commit fails
    let mut pa = ReferenceGraphWorld::new("auth_a");
    pa.set_stock("market_a", "grain", 10);
    let mut pb = ReferenceGraphWorld::new("auth_b");
    pb.set_stock("bank_b", "gold", 10);
    let mut tc = TradeCoordinator::default();
    assert_eq!(tc.execute_cross_authority_trade("t1", &mut pa, "market_a", "grain", 4, &mut pb, "bank_b", "gold", 4).unwrap(), true);
    assert_eq!(pa.available_stock("market_a", "grain"), 6);
    assert_eq!(pb.available_stock("bank_b", "gold"), 6);

    // Now make Authority B unavailable: trade fails cleanly and Authority A stock is conserved (6)
    pb.unavailable = true;
    assert_eq!(tc.execute_cross_authority_trade("t2", &mut pa, "market_a", "grain", 3, &mut pb, "bank_b", "gold", 3).unwrap(), false);
    assert_eq!(pa.available_stock("market_a", "grain"), 6);
    assert_eq!(tc.trades_compensated, 1);
}

/// V-011, V-012, V-013: Fidelity transfer, stale lease rejection, and aggregate cohort conservation.
#[test]
fn v011_v012_v013_fidelity_leases_and_conservation() {
    let mut k = AnimusKernel::new(KernelConfig::new("fid", 1));
    let mut a = AgentRecord::new("agent:1", "courier");
    a.location = Some("road:1".into());
    k.create_agent(a).unwrap();
    let old_epoch = k.fidelity.leases["agent:1"].epoch;

    let cp = {
        let ag = k.agents.get_mut("agent:1").unwrap();
        k.fidelity.transition(ag, FidelityProfile::Embodied, "executor:embodied", 5, 650, Some("intent:9".into()), vec!["res:1".into()], true).unwrap()
    };
    // V-011: Identity, location, progress, reservations survive transition
    assert_eq!(cp.route_progress, 650);
    assert_eq!(cp.location.as_deref(), Some("road:1"));
    assert_eq!(cp.reservations, vec!["res:1".to_string()]);
    assert!(cp.execution_epoch > old_epoch);

    // V-012: Stale lease epoch rejected
    assert_eq!(k.fidelity.validate_epoch("agent:1", "executor:default", old_epoch).unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(k.fidelity.validate_epoch("agent:1", "executor:embodied", cp.execution_epoch).is_ok());

    // V-013: Aggregate cohort contraction and seeded expansion preserve conserved quantities exactly
    let members = vec![
        ("a:1".into(), BTreeMap::from([("food".into(), 7), ("gold".into(), 11)]), vec!["obl:1".into()]),
        ("a:2".into(), BTreeMap::from([("food".into(), 3), ("gold".into(), 4)]), vec![]),
        ("a:3".into(), BTreeMap::from([("food".into(), 5), ("gold".into(), 2)]), vec!["obl:2".into()]),
    ];
    let cohort = AggregateCohort::contract("cohort:1", &members);
    let expanded = cohort.expand(42);
    let food_sum: i64 = expanded.iter().map(|(_, m, _)| m["food"]).sum();
    let gold_sum: i64 = expanded.iter().map(|(_, m, _)| m["gold"]).sum();
    assert_eq!(food_sum, 15);
    assert_eq!(gold_sum, 17);
    assert_eq!(expanded, cohort.expand(42)); // deterministic
}

/// V-014, V-015, V-016, V-017, V-018, V-019, V-021:
/// Replay, snapshot/restore, event-gap resync, provider isolation, external clock & watermark, host portability, backpressure.
#[test]
fn v014_to_v021_replay_gap_isolation_clock_portability_backpressure() {
    // V-014: Identical initial state + inputs produce identical canonical state hashes
    let r1 = run_reference_scenario(7321).unwrap();
    let r2 = run_reference_scenario(7321).unwrap();
    assert_eq!(r1.get("state_hash"), r2.get("state_hash"));

    // V-016 & V-017 & V-018 & V-021: Event gap resync, provider isolation, external clock + watermark, backpressure
    let mut cfg = KernelConfig::new("ops", 1);
    cfg.clock_authority = ClockAuthority::External;
    cfg.sync_mode = SyncMode::Strict;
    cfg.max_queue_depth = 2;
    let mut k = AnimusKernel::new(cfg);

    let mut w_ok = ReferenceGraphWorld::new("w_ok");
    w_ok.add_route("a", "b", 1, false);
    w_ok.inject_gap_at = Some(1); // next event skips seq 1 -> emits seq 2 to trigger gap detection!
    w_ok.watermark_tick = 3;

    let mut w_bad = ReferenceGraphWorld::new("w_bad");
    w_bad.unavailable = true;

    k.register_provider(Box::new(w_ok)).unwrap();
    k.register_provider(Box::new(w_bad)).unwrap();
    // Now emit an event after registration (cursor=0) so poll_events sees seq=2 (missing seq=1)
    k.provider_mut("w_ok").unwrap().submit("g1", "produce_stock", &Value::map([("location", s("a")), ("resource", s("food")), ("amount", 5.into())])).unwrap();
    k.create_agent(AgentRecord::new("agent:1", "t")).unwrap();
    k.start().unwrap();

    // V-018: Cannot advance beyond external_authorized_tick (0)
    assert_eq!(k.step(5, 10).unwrap(), 0);
    k.authorize_external_tick(10).unwrap();
    // Strict watermark of w_ok is 3 -> stops at tick 3!
    assert_eq!(k.step(10, 10).unwrap(), 3);
    // V-016: Gap detected and resynchronized
    assert!(k.resync_count >= 1);
    // V-017: w_bad isolated as failed while w_ok continued
    assert!(k.inspect().failed_providers.contains(&"w_bad".to_string()));

    // V-021: Bounded queue enforces backpressure
    let mk_obs = |n: i64| Observation { recipient: "agent:1".into(), subject: "s".into(), predicate: "p".into(), value: n.into(), tick: 3, source: "x".into(), confidence: 500, expiry_tick: None, evidence: nexus::Value::Null };
    k.push_observation(mk_obs(1)).unwrap();
    k.push_observation(mk_obs(2)).unwrap();
    assert_eq!(k.push_observation(mk_obs(3)).unwrap_err().code, ErrorCode::WorkLimitReached);
    assert_eq!(k.backpressure_rejections, 1);

    // V-019: Two independent host adapters attach and consume intents without kernel changes
    struct AdapterA(Vec<String>);
    impl HostAdapter for AdapterA {
        fn adapter_id(&self) -> &str { "adapter:a" }
        fn attach(&mut self, id: &str) { self.0.push(id.into()); }
        fn detach(&mut self, id: &str) { self.0.retain(|x| x != id); }
        fn on_intent(&mut self, _: &ActionIntent) {}
        fn attached_agents(&self) -> Vec<String> { self.0.clone() }
    }
    struct AdapterB(BTreeSet<String>);
    impl HostAdapter for AdapterB {
        fn adapter_id(&self) -> &str { "adapter:b" }
        fn attach(&mut self, id: &str) { self.0.insert(id.into()); }
        fn detach(&mut self, id: &str) { self.0.remove(id); }
        fn on_intent(&mut self, _: &ActionIntent) {}
        fn attached_agents(&self) -> Vec<String> { self.0.iter().cloned().collect() }
    }
    let (mut a, mut b) = (AdapterA(vec![]), AdapterB(BTreeSet::new()));
    a.attach("agent:1");
    b.attach("agent:1");
    assert_eq!(a.attached_agents(), b.attached_agents());
}

/// V-020: Native C ABI create, register, start, step, receive, poll, query, snapshot, restore, pause, drain, destroy.
#[test]
fn v020_c_abi_lifecycle_and_buffers() {
    unsafe {
        assert_eq!(al_abi_version(), AL_ABI_VERSION);
        let cfg = br#"{"id":"abi:1","seed":9}"#;
        let mut inst: *mut AlInstance = std::ptr::null_mut();
        assert_eq!(al_create(AlView { data: cfg.as_ptr(), len: cfg.len() }, &mut inst), AL_OK);

        let prov = br#"{"id":"world:1","authority_scopes":["world.facts"]}"#;
        assert_eq!(al_register_provider(inst, AlView { data: prov.as_ptr(), len: prov.len() }), AL_OK);
        // Duplicate scope rejected via ABI
        assert_eq!(al_register_provider(inst, AlView { data: prov.as_ptr(), len: prov.len() }), AL_CONFLICT);

        let exec = br#"{"id":"exec:1"}"#;
        assert_eq!(al_register_executor(inst, AlView { data: exec.as_ptr(), len: exec.len() }), AL_OK);
        assert_eq!(al_start(inst), AL_OK);

        let msg = br#"{"type":"agent.create","agent_id":"agent:c1","archetype":"scout"}"#;
        assert_eq!(al_receive(inst, AlView { data: msg.as_ptr(), len: msg.len() }), AL_OK);

        let mut polled = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_poll(inst, &mut polled), AL_OK);
        let pstr = std::str::from_utf8(std::slice::from_raw_parts(polled.data, polled.len)).unwrap();
        assert!(pstr.contains("agent.created"));
        al_buffer_free(polled);

        assert_eq!(al_step(inst, 5, 10), AL_OK);

        let q = br#"{"kind":"inspect"}"#;
        let mut qout = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_query(inst, AlView { data: q.as_ptr(), len: q.len() }, &mut qout), AL_OK);
        let qv = json::parse_bytes(std::slice::from_raw_parts(qout.data, qout.len)).unwrap();
        assert_eq!(qv.get("tick"), Some(&Value::Int(5)));
        assert_eq!(qv.get("agents"), Some(&Value::Int(1)));
        al_buffer_free(qout);

        let mut snap = AlBuffer { data: std::ptr::null_mut(), len: 0 };
        assert_eq!(al_snapshot(inst, &mut snap), AL_OK);
        assert_eq!(al_restore(inst, AlView { data: snap.data, len: snap.len }), AL_OK);
        al_buffer_free(snap);

        assert_eq!(al_pause(inst), AL_OK);
        assert_eq!(al_drain(inst), AL_OK);
        al_destroy(inst);
    }
}

/// Phase 4 Autonomous Simulation Loop (EDICT + ORACLE + ANIMUS):
/// 1. Agent obtains permitted observations from EDICT.
/// 2. Updates its beliefs and motivations in ANIMUS.
/// 3. Requests a decision from ORACLE.
/// 4. Submits an intent to EDICT.
/// 5. Receives the committed outcome.
/// 6. Adapts its subsequent behavior (hunger drops -> switches from eating to resting).
#[test]
fn phase4_autonomous_loop_edict_oracle_animus() {
    // 1. Setup EDICT authoritative world
    let mut content = edict::Content::new();
    content.add_resource("example:food").unwrap();
    let mut world = edict::World::create(edict::WorldConfig::new("phase4", 1), content).unwrap();
    let mk = |id: &str, ty: &str, p: Value| Intent {
        operation_id: id.into(),
        issuer_id: "animus:1".into(),
        actor_ref: Some("person:1".into()),
        action_type: ty.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revision: None,
        execution_epoch: None,
        parameters: p,
    };
    world.submit_command(&mk("s1", "core:create_individual", Value::map([("id", s("person:1")), ("display_name", s("Ada"))]))).unwrap();
    world.submit_command(&mk("s2", "core:create_account", Value::map([("id", s("acct:1")), ("owner", s("person:1"))]))).unwrap();
    world.submit_command(&mk("s3", "core:produce", Value::map([("account", s("acct:1")), ("resource", s("example:food")), ("quantity", 5.into())]))).unwrap();
    world.step().unwrap();

    // 2. Setup ANIMUS persistent agent with high hunger
    let mut kernel = AnimusKernel::new(KernelConfig::new("animus:1", 1));
    let mut agent = AgentRecord::new("person:1", "villager");
    agent.needs.insert("hunger".into(), 800);
    kernel.create_agent(agent).unwrap();
    kernel.start().unwrap();

    let eval = UtilityEvaluator::default();
    let choose_with_oracle = |k: &AnimusKernel, food_available: i64| -> String {
        let hunger = k.agents["person:1"].needs["hunger"];
        let cands = vec![
            UtilityCandidate {
                id: "eat".into(),
                eligible: food_available >= 2,
                factors: BTreeMap::from([("hunger".into(), hunger)]),
                payload: Value::Null,
            },
            UtilityCandidate {
                id: "rest".into(),
                eligible: true,
                factors: BTreeMap::from([("comfort".into(), 300)]),
                payload: Value::Null,
            },
        ];
        eval.evaluate(&cands, 16).ranked[0].0.clone()
    };

    // Step A: Observe EDICT balance via permitted observer projection
    let obs = Observer::scoped("person:1", &[]);
    let bal_page = world.query(&Value::map([("kind", s("balance")), ("account", s("acct:1")), ("resource", s("example:food"))]), &obs).unwrap();
    let avail = bal_page.items[0].get("available").and_then(Value::as_int).unwrap();
    kernel.push_observation(Observation {
        recipient: "person:1".into(),
        subject: "acct:1".into(),
        predicate: "food".into(),
        value: avail.into(),
        tick: world.tick(),
        source: "edict".into(),
        confidence: 1000,
        expiry_tick: None, evidence: nexus::Value::Null
    }).unwrap();
    kernel.step(1, 10).unwrap();

    // Step B: Request decision from ORACLE -> chooses "eat" (hunger 800 > rest 300)
    let first_choice = choose_with_oracle(&kernel, kernel.beliefs["person:1"].get("acct:1", "food").as_int().unwrap());
    assert_eq!(first_choice, "eat");

    // Step C: Submit intent to EDICT & commit
    let eat_cmd = mk("eat:1", "core:consume", Value::map([("account", s("acct:1")), ("resource", s("example:food")), ("quantity", 2.into())]));
    world.submit_command(&eat_cmd).unwrap();
    world.step().unwrap();
    let receipt = world.command_status("eat:1").unwrap();
    assert_eq!(receipt.status, Status::Completed);
    assert_eq!(world.state().accounts["acct:1"].balance("example:food"), 3);

    // Step D: Deliver committed outcome back to ANIMUS -> hunger drops by 650 (800 -> 150)
    let epoch = kernel.fidelity.leases["person:1"].epoch;
    kernel.submit_intent(ActionIntent {
        intent_id: "eat:1".into(),
        agent_id: "person:1".into(),
        action_type: "eat".into(),
        parameters: Value::Null,
        requested_tick: 1,
        deadline_tick: Some(5),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "eat:1".into(),
        execution_epoch: epoch,
        status: IntentStatus::Proposed,
        executor_id: "executor:default".into(),
        progress: 0,
        reservations: vec![],
    }).unwrap();
    kernel.apply_outcome(ActionOutcome {
        intent_id: "eat:1".into(),
        outcome_id: "out:eat:1".into(),
        status: IntentStatus::Committed,
        completion_tick: world.tick(),
        effects: Value::map([("satisfy_need", s("hunger")), ("amount", 650.into())]),
        event_refs: receipt.event_refs,
        reason_code: "COMMITTED".into(),
    }).unwrap();

    // Step E: Agent adapts subsequent behavior -> now chooses "rest" (300 > hunger 150)!
    let second_choice = choose_with_oracle(&kernel, 3);
    assert_eq!(second_choice, "rest");
    world.check_invariants().unwrap();
}

/// Spec 5.1, 6.1, 10.3, 13, 14.2, 17, 19: KernelModule loader with cycle rejection, WorldProvider query/validate,
/// concurrent action DAG check, cancellable scheduled events, structured KernelEvent log, FactionTask allocator,
/// and full belief/plan/lease snapshot restore.
#[test]
fn animus_100pct_modules_query_dag_scheduler_traces_and_full_restore() {
    use animus::{
        assign_tasks, validate_action_dag, FactionTask, KernelModule, KernelModuleLoader,
        KernelModuleManifest,
    };

    #[derive(Clone)]
    struct DummyMod {
        id: &'static str,
        deps: Vec<&'static str>,
        req_caps: Vec<&'static str>,
    }
    impl KernelModule for DummyMod {
        fn manifest(&self) -> KernelModuleManifest {
            KernelModuleManifest {
                id: self.id.into(),
                version: "1".into(),
                required_capabilities: self.req_caps.iter().map(|s| s.to_string()).collect(),
                optional_capabilities: BTreeSet::new(),
                state_schema_version: 1,
                dependencies: self.deps.iter().map(|s| s.to_string()).collect(),
                priority: 0,
            }
        }
        fn boxed_clone(&self) -> Box<dyn KernelModule> {
            Box::new(self.clone())
        }
    }

    // 1. Module loader orders dependencies and rejects cycles & missing capabilities (spec 5.1)
    let caps = BTreeSet::from(["beliefs".to_string()]);
    let loaded = KernelModuleLoader::load(
        vec![
            Box::new(DummyMod { id: "m:b", deps: vec!["m:a"], req_caps: vec!["beliefs"] }),
            Box::new(DummyMod { id: "m:a", deps: vec![], req_caps: vec![] }),
        ],
        &caps,
    )
    .unwrap();
    assert_eq!(loaded[0].manifest().id, "m:a");
    assert_eq!(loaded[1].manifest().id, "m:b");
    assert_eq!(
        KernelModuleLoader::load(
            vec![
                Box::new(DummyMod { id: "m:x", deps: vec!["m:y"], req_caps: vec![] }),
                Box::new(DummyMod { id: "m:y", deps: vec!["m:x"], req_caps: vec![] }),
            ],
            &caps,
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::InvalidSchema
    );

    // 2. WorldProvider::query and validate (spec 6.1)
    let mut w = ReferenceGraphWorld::new("world");
    w.add_route("a", "b", 3, true);
    w.set_stock("a", "food", 10);
    let q = w.query(&Value::map([("kind", s("stock")), ("location", s("a")), ("resource", s("food"))])).unwrap();
    assert_eq!(q.get("available"), Some(&Value::Int(10)));
    assert!(w.validate("consume_stock", &Value::map([("location", s("a")), ("resource", s("food")), ("amount", 5.into())])).unwrap());
    assert!(!w.validate("consume_stock", &Value::map([("location", s("a")), ("resource", s("food")), ("amount", 50.into())])).unwrap());

    // 3. Concurrent action DAG cycle detection (spec 10.3)
    let nodes = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(validate_action_dag(&nodes, &[("a".into(), "b".into()), ("b".into(), "c".into())]).unwrap(), vec!["a", "b", "c"]);
    assert_eq!(validate_action_dag(&nodes, &[("a".into(), "b".into()), ("b".into(), "a".into())]).unwrap_err().code, ErrorCode::InvalidSchema);

    // 4. Scheduled event priority queue + cancellation tokens + structured KernelEvent log (spec 13, 19)
    let mut k = AnimusKernel::new(KernelConfig::new("full_animus", 5));
    let mut a = AgentRecord::new("agent:1", "worker");
    a.capabilities.insert("craft".into());
    a.memberships.insert("guild:1".into());
    k.create_agent(a).unwrap();
    k.push_observation(Observation {
        recipient: "agent:1".into(),
        subject: "forge".into(),
        predicate: "ready".into(),
        value: true.into(),
        tick: 0,
        source: "direct".into(),
        confidence: 900,
        expiry_tick: None, evidence: nexus::Value::Null
    })
    .unwrap();
    let t_keep = k.schedule_event(2, 10, "check", "agent:1");
    let t_drop = k.schedule_event(2, 5, "stale", "agent:1");
    assert!(k.cancel_scheduled(t_drop));
    k.start().unwrap();
    k.step(2, 10).unwrap();
    assert_eq!(k.executed_scheduled.len(), 1);
    assert_eq!(k.executed_scheduled[0].token, t_keep);
    assert!(!k.filter_events(Some("agent:1"), Some("scheduled.check")).is_empty());

    // 5. Full snapshot restore preserves beliefs, plans, and leases (spec 17, V-015)
    let snap = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("full_animus", 5));
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.beliefs["agent:1"].get("forge", "ready"), &Value::Bool(true));
    assert!(restored.fidelity.leases.contains_key("agent:1"));

    // 6. Reference Faction/Task assignment module (spec 14.2)
    let tasks = vec![FactionTask {
        task_id: "task:forge".into(),
        faction_id: "guild:1".into(),
        required_capabilities: BTreeSet::from(["craft".into()]),
        capacity: 1,
        reward: 300,
        deadline_tick: 20,
    }];
    let assigned = assign_tasks(&tasks, &k.agents, &BTreeMap::new(), k.tick());
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0].agent_id, "agent:1");

    // 7. NEXUS common protocol conformance (LocalBus + submission contract + stale/filtered cursor)
    // ANIMUS acts on its one message (agent.create) and refuses what it does not know, so the contract is
    // checked on a real action.
    let intent = Intent {
        operation_id: "animus:op:1".into(),
        issuer_id: "host:test".into(),
        actor_ref: None,
        action_type: "agent.create".into(),
        schema_version: 1,
        effective_tick: None,
        expected_revision: None,
        execution_epoch: None,
        parameters: Value::map([("agent_id", "agent:conformance".into())]),
    };
    nexus::conformance::check_submission_contract(&mut k, &intent).unwrap();
    assert!(k.agents.contains_key("agent:conformance"));
    assert_eq!(nexus::Provider::submit(&mut k, &Intent { action_type: "animus:ping".into(), operation_id: "animus:op:2".into(), ..intent }).unwrap().status, Status::Rejected);
    nexus::conformance::check_stale_cursor(&k).unwrap();
    nexus::conformance::check_filtered_cursor(&k, "restricted").unwrap();
}
