//! Aggregate conservation (spec 12.2: "Conserve declared quantities during expansion and contraction. Use a
//! seeded allocation rule for reproducible reconstruction."; V-013: "Expansion and contraction preserve declared
//! conserved quantities."). A cohort's total is an `i64` and `contract` sums whatever the members hold, and spec
//! 14.1 says a balance is nonnegative ("Represent a resource balance as a nonnegative quantity with a unit and an
//! owner"), so the expansion conserves every total the type admits: a signed total as exactly as a nonnegative
//! one, which expands as it always did.

use animus::fidelity::AggregateCohort;
use std::collections::BTreeMap;

type Ledger = Vec<(String, BTreeMap<String, i64>, Vec<String>)>;

fn holdings(resource: &str, quantities: &[i64]) -> Ledger {
    quantities.iter().enumerate().map(|(i, q)| (format!("a:{}", i + 1), BTreeMap::from([(resource.to_string(), *q)]), Vec::new())).collect()
}

fn shares(resource: &str, expanded: &[(String, BTreeMap<String, i64>, Vec<String>)]) -> Vec<i64> {
    expanded.iter().map(|(_, m, _)| m[resource]).collect()
}

/// The seeded rule: every share is the Euclidean quotient of the total, or one more for the remainder's worth of
/// members counting from the seed-rotated offset, so the shares sum to the total for any total and any seed.
fn assert_euclidean_shares(resource: &str, cohort: &AggregateCohort, seed: u64) {
    let members = cohort.member_ids.len();
    let n = members as i64;
    let total = cohort.conserved_totals[resource];
    let (quotient, remainder) = (total.div_euclid(n), total.rem_euclid(n));
    let s = shares(resource, &cohort.expand(seed));
    let offset = (seed % members as u64) as usize;
    let expected: Vec<i64> = (0..members).map(|idx| quotient + i64::from((idx + members - offset) % members < remainder as usize)).collect();
    assert_eq!(s, expected, "{resource} total {total}, {n} members, seed {seed}");
    assert_eq!(s.iter().sum::<i64>(), total, "{resource} total {total}, {n} members, seed {seed}");
}

#[test]
fn expansion_conserves_signed_and_boundary_totals() {
    use animus::fidelity::AggregationPolicy;
    // A nonnegative total expands exactly as before under StatisticalRedistribution: food held [7, 3, 6]
    // (total 16 = 5 * 3 + 1) is [6, 5, 5] at seed 0, and the one remainder goes to the member the seed rotates
    // to: [5, 6, 5] at seed 1, [5, 5, 6] at seed 2, and seed 7 is seed 7 mod 3.
    let cohort = AggregateCohort::contract_with_policy("cohort:food", &holdings("food", &[7, 3, 6]), AggregationPolicy::StatisticalRedistribution);
    assert_eq!(cohort.conserved_totals["food"], 16);
    assert_eq!(shares("food", &cohort.expand(0)), vec![6, 5, 5]);
    assert_eq!(shares("food", &cohort.expand(1)), vec![5, 6, 5]);
    assert_eq!(shares("food", &cohort.expand(2)), vec![5, 5, 6]);
    assert_eq!(cohort.expand(7), cohort.expand(1));

    // A signed total with a remainder is conserved: food held [-2, -3, -2] (total -7 = -3 * 3 + 2) expands to two
    // shares of -2 and one of -3, the two counting from the seed's offset, and sums to -7 at every seed. Before,
    // the remainder was the negative `-7 % 3` cast to `usize`, so every member took an extra unit and the
    // expansion summed to -3. Obligations are kept.
    let mut debt = holdings("food", &[-2, -3, -2]);
    debt[1].2.push("obl:1".into());
    let cohort = AggregateCohort::contract_with_policy("cohort:debt", &debt, AggregationPolicy::StatisticalRedistribution);
    assert_eq!(cohort.conserved_totals["food"], -7);
    assert_eq!(shares("food", &cohort.expand(0)), vec![-2, -2, -3]);
    assert_eq!(shares("food", &cohort.expand(1)), vec![-3, -2, -2]);
    assert_eq!(shares("food", &cohort.expand(2)), vec![-2, -3, -2]);
    assert_eq!(cohort.expand(5), cohort.expand(2));
    let expanded = cohort.expand(1);
    assert_eq!(expanded.iter().map(|(id, _, _)| id.as_str()).collect::<Vec<_>>(), vec!["a:1", "a:2", "a:3"]);
    assert_eq!(expanded[1].2, vec!["obl:1".to_string()]);
    assert!(expanded[0].2.is_empty() && expanded[2].2.is_empty());

    // [0, 0, -1] (total -1 = -1 * 3 + 2): two shares of 0 and one of -1, summing to -1; at seed 0 the ledger it
    // came from. Before, it expanded to [1, 1, 1].
    let cohort = AggregateCohort::contract_with_policy("cohort:small", &holdings("food", &[0, 0, -1]), AggregationPolicy::StatisticalRedistribution);
    assert_eq!(cohort.conserved_totals["food"], -1);
    assert_eq!(shares("food", &cohort.expand(0)), vec![0, 0, -1]);
    assert_eq!(shares("food", &cohort.expand(1)), vec![-1, 0, 0]);
    assert_eq!(shares("food", &cohort.expand(2)), vec![0, -1, 0]);

    // One member alone takes the whole total, signed or not, at any seed.
    for total in [7i64, -7, 0, -1] {
        let cohort = AggregateCohort::contract_with_policy("cohort:one", &holdings("food", &[total]), AggregationPolicy::StatisticalRedistribution);
        for seed in [0u64, 1, 9] {
            assert_eq!(shares("food", &cohort.expand(seed)), vec![total], "total {total}, seed {seed}");
        }
    }

    // An empty cohort expands to nothing.
    let cohort = AggregateCohort::contract_with_policy("cohort:empty", &[], AggregationPolicy::StatisticalRedistribution);
    assert!(cohort.conserved_totals.is_empty());
    assert!(cohort.expand(3).is_empty());

    // The rule for every total and member count in range: the shares are the Euclidean quotient and the rotated
    // remainder, and they sum to the total at every seed.
    for n in 1..=5i64 {
        for total in -20..=20 {
            let cohort = AggregateCohort::contract_with_policy("cohort:sweep", &holdings("food", &vec![0; n as usize - 1].into_iter().chain([total]).collect::<Vec<_>>()), AggregationPolicy::StatisticalRedistribution);
            assert_eq!(cohort.conserved_totals["food"], total);
            for seed in 0..6u64 {
                assert_euclidean_shares("food", &cohort, seed);
            }
        }
    }
}

#[test]
fn protected_subjects_retain_attributes_ownership_and_obligations_across_transitions() {
    use animus::fidelity::AggregationPolicy;
    use animus::kernel::{AnimusKernel, KernelConfig};
    use nexus::Value;
    use std::collections::BTreeSet;

    let members = vec![
        ("hero:1".to_string(), BTreeMap::from([("gold".into(), 100), ("food".into(), 12)]), vec!["oath:crown".into()]),
        ("villager:1".to_string(), BTreeMap::from([("gold".into(), 5), ("food".into(), 4)]), vec!["tax:1".into()]),
        ("villager:2".to_string(), BTreeMap::from([("gold".into(), 7), ("food".into(), 2)]), vec![]),
    ];
    let protected = BTreeSet::from(["hero:1".to_string()]);
    let attrs = BTreeMap::from([(
        "hero:1".to_string(),
        BTreeMap::from([("title".to_string(), Value::from("marshal")), ("rank".to_string(), Value::Int(9))]),
    )]);

    // Even under StatisticalRedistribution, the protected subject keeps exact ownership, attributes, and obligations.
    let cohort = AggregateCohort::contract_with_protected(
        "cohort:mixed",
        &members,
        AggregationPolicy::StatisticalRedistribution,
        protected,
        attrs.clone(),
    );

    // Repeated contraction/expansion cycles + snapshot/restore preserve protected state exactly.
    let mut k = AnimusKernel::new(KernelConfig::new("an10-t2", 7));
    k.fidelity.cohorts.insert("cohort:mixed".into(), cohort);
    let snap = k.export_snapshot();
    let mut restored = AnimusKernel::new(KernelConfig::new("an10-t2", 7));
    restored.restore_snapshot(&snap).unwrap();

    let c = &restored.fidelity.cohorts["cohort:mixed"];
    assert_eq!(c.protected_attributes.get("hero:1"), attrs.get("hero:1"), "protected attributes survive restore");

    for seed in 0..5u64 {
        let expanded = c.expand(seed);
        let hero = expanded.iter().find(|(id, _, _)| id == "hero:1").expect("hero present");
        assert_eq!(hero.1["gold"], 100, "protected ownership of gold retained at seed {seed}");
        assert_eq!(hero.1["food"], 12, "protected ownership of food retained at seed {seed}");
        assert_eq!(hero.2, vec!["oath:crown".to_string()], "protected obligations retained");

        // Total quantities across all members remain conserved.
        let gold_sum: i64 = expanded.iter().map(|(_, m, _)| m["gold"]).sum();
        let food_sum: i64 = expanded.iter().map(|(_, m, _)| m["food"]).sum();
        assert_eq!(gold_sum, 112);
        assert_eq!(food_sum, 18);
    }
}

#[test]
fn stale_executor_outcomes_are_rejected_without_state_change() {
    use animus::kernel::{AnimusKernel, KernelConfig};
    use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
    use nexus::{ErrorCode, Value};

    let mut k = AnimusKernel::new(KernelConfig::new("an10-t3", 9));
    k.create_agent(AgentRecord::new("agent:a", "scout")).unwrap();

    // Grant lease to executor:old and submit an intent under lease1.epoch.
    let lease1 = k.fidelity.grant_lease("agent:a", "executor:old");
    let ep1 = lease1.epoch;

    let intent = ActionIntent {
        intent_id: "intent.1".into(),
        agent_id: "agent:a".into(),
        action_type: "scout".into(),
        parameters: Value::Null,
        requested_tick: 1,
        deadline_tick: Some(50),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "an10-t3/intent.1".into(),
        execution_epoch: ep1,
        status: IntentStatus::Proposed,
        executor_id: "executor:old".into(),
        progress: 0,
        reservations: Vec::new(),
    };
    k.submit_intent(intent).unwrap();

    // Transfer execution authority to executor:new -> next epoch (single active authority, old executor fenced).
    let lease2 = k.fidelity.grant_lease("agent:a", "executor:new");
    let ep2 = lease2.epoch;
    assert!(ep2 > ep1);
    assert_eq!(k.fidelity.leases.current("agent:a").unwrap().holder, "executor:new");

    // Stale outcome from executor:old (epoch 1) via apply_outcome is rejected without mutating intent or applied_outcomes.
    let stale = ActionOutcome {
        intent_id: "intent.1".into(),
        outcome_id: "out.stale.1".into(),
        status: IntentStatus::Committed,
        completion_tick: 2,
        effects: Value::Null,
        event_refs: Vec::new(),
        reason_code: "OK".into(),
    };
    let before_hash = k.state_hash();
    let err = k.apply_outcome(stale.clone()).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotAuthorised, "stale executor outcome must be rejected");
    assert_eq!(k.intents["intent.1"].status, IntentStatus::Dispatched, "intent state must not mutate on stale outcome");
    assert_eq!(k.state_hash(), before_hash, "rejected stale outcome must cause zero state change");
    assert!(
        k.event_log.iter().any(|e| e.event_type == "outcome.rejected" && e.reason_code == "STALE_EPOCH"),
        "diagnostic outcome.rejected event recorded"
    );

    // Explicit executor/epoch check via apply_outcome_from also rejects stale epoch on a fresh epoch-2 intent.
    let intent2 = ActionIntent {
        intent_id: "intent.2".into(),
        agent_id: "agent:a".into(),
        action_type: "scout".into(),
        parameters: Value::Null,
        requested_tick: 2,
        deadline_tick: Some(50),
        expected_revisions: BTreeMap::new(),
        idempotency_key: "an10-t3/intent.2".into(),
        execution_epoch: ep2,
        status: IntentStatus::Proposed,
        executor_id: "executor:new".into(),
        progress: 0,
        reservations: Vec::new(),
    };
    k.submit_intent(intent2).unwrap();

    let err2 = k
        .apply_outcome_from(
            ActionOutcome {
                intent_id: "intent.2".into(),
                outcome_id: "out.stale.2".into(),
                status: IntentStatus::Committed,
                completion_tick: 3,
                effects: Value::Null,
                event_refs: Vec::new(),
                reason_code: "OK".into(),
            },
            "executor:old",
            ep1,
        )
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::NotAuthorised);
    assert_eq!(k.intents["intent.2"].status, IntentStatus::Dispatched);

    // Current executor at ep2 succeeds.
    assert!(k
        .apply_outcome_from(
            ActionOutcome {
                intent_id: "intent.2".into(),
                outcome_id: "out.valid.2".into(),
                status: IntentStatus::Committed,
                completion_tick: 3,
                effects: Value::Null,
                event_refs: Vec::new(),
                reason_code: "OK".into(),
            },
            "executor:new",
            ep2,
        )
        .unwrap());
    assert_eq!(k.intents["intent.2"].status, IntentStatus::Committed);
}

#[test]
fn statistical_redistribution_occurs_only_when_policy_permits_it() {
    use animus::fidelity::AggregationPolicy;

    let ledger = holdings("food", &[7, 3, 6]);

    // Default policy is ExactPreservation: no statistical redistribution occurs regardless of seed.
    let exact = AggregateCohort::contract("cohort:exact", &ledger);
    assert_eq!(exact.policy, AggregationPolicy::ExactPreservation);
    for seed in 0..5u64 {
        assert_eq!(
            shares("food", &exact.expand(seed)),
            vec![7, 3, 6],
            "ExactPreservation restores per-member allocations without redistribution at seed {seed}"
        );
    }

    // Only when StatisticalRedistribution is explicitly configured does seeded redistribution occur.
    let stats = AggregateCohort::contract_with_policy("cohort:stats", &ledger, AggregationPolicy::StatisticalRedistribution);
    assert_eq!(stats.policy, AggregationPolicy::StatisticalRedistribution);
    assert_eq!(shares("food", &stats.expand(0)), vec![6, 5, 5]);
    assert_eq!(shares("food", &stats.expand(1)), vec![5, 6, 5]);
    assert_eq!(shares("food", &stats.expand(2)), vec![5, 5, 6]);
}
