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
    // A nonnegative total expands exactly as before: food held [7, 3, 6] (total 16 = 5 * 3 + 1) is [6, 5, 5] at
    // seed 0, and the one remainder goes to the member the seed rotates to: [5, 6, 5] at seed 1, [5, 5, 6] at
    // seed 2, and seed 7 is seed 7 mod 3.
    let cohort = AggregateCohort::contract("cohort:food", &holdings("food", &[7, 3, 6]));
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
    let cohort = AggregateCohort::contract("cohort:debt", &debt);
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
    let cohort = AggregateCohort::contract("cohort:small", &holdings("food", &[0, 0, -1]));
    assert_eq!(cohort.conserved_totals["food"], -1);
    assert_eq!(shares("food", &cohort.expand(0)), vec![0, 0, -1]);
    assert_eq!(shares("food", &cohort.expand(1)), vec![-1, 0, 0]);
    assert_eq!(shares("food", &cohort.expand(2)), vec![0, -1, 0]);

    // One member alone takes the whole total, signed or not, at any seed.
    for total in [7i64, -7, 0, -1] {
        let cohort = AggregateCohort::contract("cohort:one", &holdings("food", &[total]));
        for seed in [0u64, 1, 9] {
            assert_eq!(shares("food", &cohort.expand(seed)), vec![total], "total {total}, seed {seed}");
        }
    }

    // An empty cohort expands to nothing.
    let cohort = AggregateCohort::contract("cohort:empty", &[]);
    assert!(cohort.conserved_totals.is_empty());
    assert!(cohort.expand(3).is_empty());

    // The rule for every total and member count in range: the shares are the Euclidean quotient and the rotated
    // remainder, and they sum to the total at every seed.
    for n in 1..=5i64 {
        for total in -20..=20 {
            let cohort = AggregateCohort::contract("cohort:sweep", &holdings("food", &vec![0; n as usize - 1].into_iter().chain([total]).collect::<Vec<_>>()));
            assert_eq!(cohort.conserved_totals["food"], total);
            for seed in 0..6u64 {
                assert_euclidean_shares("food", &cohort, seed);
            }
        }
    }
}
