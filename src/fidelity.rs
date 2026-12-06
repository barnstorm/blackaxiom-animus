//! Simulation fidelity profiles, execution lease fencing, safe checkpoint conversion,
//! and conserved-quantity aggregate cohorts (spec 12, V-011, V-012, V-013).

use crate::types::{AgentRecord, FidelityProfile};
use nexus::provider::{Lease, LeaseManager};
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use std::collections::BTreeMap;

/// Resumable action checkpoint transferred during a fidelity transition (spec 12.2, V-011).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityCheckpoint {
    pub agent_id: String,
    pub from_profile: FidelityProfile,
    pub to_profile: FidelityProfile,
    pub location: Option<String>,
    pub route_progress: i64,
    pub tick: Tick,
    pub active_intent_id: Option<String>,
    pub reservations: Vec<String>,
    pub execution_epoch: u64,
}

/// Aggregate cohort preserving identities, obligations, and conserved quantities during
/// contraction and seeded deterministic expansion (spec 12.2, V-013).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateCohort {
    pub cohort_id: String,
    pub member_ids: Vec<String>,
    pub conserved_totals: BTreeMap<String, i64>,
    pub member_obligations: BTreeMap<String, Vec<String>>,
}

impl AggregateCohort {
    /// Contracts individual agent resource ledgers into an aggregate cohort without losing any quantity.
    pub fn contract(
        cohort_id: &str,
        members: &[(String, BTreeMap<String, i64>, Vec<String>)],
    ) -> Self {
        let mut member_ids = Vec::new();
        let mut conserved_totals: BTreeMap<String, i64> = BTreeMap::new();
        let mut member_obligations: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, resources, obligations) in members {
            member_ids.push(id.clone());
            for (r, q) in resources {
                *conserved_totals.entry(r.clone()).or_insert(0) += *q;
            }
            if !obligations.is_empty() {
                member_obligations.insert(id.clone(), obligations.clone());
            }
        }
        member_ids.sort();
        AggregateCohort { cohort_id: cohort_id.into(), member_ids, conserved_totals, member_obligations }
    }

    /// The ledger as a snapshot writes it (spec 17; A12: identities and committed obligations are kept across a save).
    pub fn to_value(&self) -> Value {
        Value::map([
            ("cohort_id", self.cohort_id.as_str().into()),
            ("member_ids", Value::List(self.member_ids.iter().map(|s| s.as_str().into()).collect())),
            ("conserved_totals", Value::Map(self.conserved_totals.iter().map(|(r, q)| (r.clone(), (*q).into())).collect())),
            (
                "member_obligations",
                Value::Map(self.member_obligations.iter().map(|(id, obligations)| (id.clone(), Value::List(obligations.iter().map(|s| s.as_str().into()).collect()))).collect()),
            ),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let strings = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Some(AggregateCohort {
            cohort_id: v.get("cohort_id")?.as_str()?.to_string(),
            member_ids: strings("member_ids"),
            conserved_totals: v.get("conserved_totals").and_then(Value::as_map).map(|m| m.iter().filter_map(|(r, q)| q.as_int().map(|q| (r.clone(), q))).collect()).unwrap_or_default(),
            member_obligations: v
                .get("member_obligations")
                .and_then(Value::as_map)
                .map(|m| m.iter().filter_map(|(id, l)| l.as_list().map(|l| (id.clone(), l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))).collect())
                .unwrap_or_default(),
        })
    }

    /// Expands the cohort back into per-member allocations, conserving every declared quantity exactly (V-013).
    pub fn expand(&self, seed: u64) -> Vec<(String, BTreeMap<String, i64>, Vec<String>)> {
        let n = self.member_ids.len() as i64;
        if n == 0 {
            return Vec::new();
        }
        let mut out: Vec<(String, BTreeMap<String, i64>, Vec<String>)> = self
            .member_ids
            .iter()
            .map(|id| (id.clone(), BTreeMap::new(), self.member_obligations.get(id).cloned().unwrap_or_default()))
            .collect();
        // Deterministic rotation offset derived from seed for remainder distribution.
        let len = out.len();
        let offset = (seed % (n as u64)) as usize;
        for (res, &total) in &self.conserved_totals {
            // Euclidean division: the remainder is never negative, so a signed total is shared out to sum to itself
            // as a nonnegative one is (a truncating remainder went negative, and cast to usize it gave every member
            // the extra unit).
            let base = total.div_euclid(n);
            let rem = total.rem_euclid(n) as usize;
            for (idx, (_, alloc, _)) in out.iter_mut().enumerate() {
                let extra = if (idx + len - offset) % len < rem { 1 } else { 0 };
                alloc.insert(res.clone(), base + extra);
            }
        }
        out
    }
}

/// Manages execution leases, hysteresis, minimum residence time, and 9-step fidelity transitions.
///
/// An agent's execution lease is NEXUS's `Lease` (NEXUS §13: revocable, fenced by a monotonic epoch), held in a
/// `nexus::LeaseManager` with the agent id as its scope and the executor id as its holder: one lease type
/// across the suite (AGENTS.md rule 2), and one manager for the leases of every part.
#[derive(Clone, Debug)]
pub struct FidelityManager {
    pub min_residence_ticks: Tick,
    /// Each agent's execution lease, by agent id (the lease's scope).
    pub leases: LeaseManager,
    /// Cohort ledgers (spec 12.2): state, saved with the snapshot and part of the hashed state.
    pub cohorts: BTreeMap<String, AggregateCohort>,
    /// Every transition made, newest last: history, not state. Each is published as a kernel event (spec 12.2 step 9),
    /// nothing reads a checkpoint back once its transition is done, and the list is not bounded; so it is not saved
    /// and not hashed, and a restored kernel's state hash equals the saved one's after a transition.
    pub transitions: Vec<FidelityCheckpoint>,
}

impl Default for FidelityManager {
    fn default() -> Self {
        FidelityManager {
            min_residence_ticks: 0,
            leases: LeaseManager::new(),
            cohorts: BTreeMap::new(),
            transitions: Vec::new(),
        }
    }
}

impl FidelityManager {
    pub fn new(min_residence_ticks: Tick) -> Self {
        FidelityManager { min_residence_ticks, ..Self::default() }
    }

    /// Grants the execution lease for `agent_id` to `executor_id`, replacing whatever was held before: an
    /// active lease is revoked first and the new one carries the next epoch (AUTH-006, AUTH-007; spec 12.2
    /// steps 5 to 7). That is a `LeaseManager::transfer`.
    pub fn grant_lease(&mut self, agent_id: &str, executor_id: &str) -> Lease {
        // A transfer revokes an active lease before it grants, so it never meets the conflict `grant` refuses.
        self.leases.transfer(agent_id, executor_id).expect("a transfer revokes an active lease before it grants one")
    }

    /// Validates that an executor command carries the current active execution epoch (V-012).
    pub fn validate_epoch(&self, agent_id: &str, executor_id: &str, epoch: u64) -> Result<()> {
        self.leases.validate(agent_id, executor_id, epoch)
    }

    /// Executes the 9-step fidelity transition procedure (spec 12.2, V-011):
    /// checks pin/hysteresis, captures checkpoint, revokes old lease, increments epoch, grants new lease, updates agent.
    pub fn transition(
        &mut self,
        agent: &mut AgentRecord,
        target: FidelityProfile,
        new_executor: &str,
        tick: Tick,
        route_progress: i64,
        active_intent_id: Option<String>,
        reservations: Vec<String>,
        force: bool,
    ) -> Result<FidelityCheckpoint> {
        if agent.fidelity_pinned && !force {
            return Err(NexusError::new(ErrorCode::PreconditionFailed, format!("agent {} fidelity is pinned", agent.agent_id)));
        }
        if !force && tick - agent.fidelity_since_tick < self.min_residence_ticks {
            return Err(NexusError::new(
                ErrorCode::PreconditionFailed,
                format!("agent {} within minimum residence window", agent.agent_id),
            ));
        }
        // Revoke the previous lease before granting the replacement (AUTH-007, spec 12.2 step 5): `grant_lease`
        // transfers, so it revokes an active lease and grants the next epoch (steps 6 and 7).
        let new_lease = self.grant_lease(&agent.agent_id, new_executor);
        let cp = FidelityCheckpoint {
            agent_id: agent.agent_id.clone(),
            from_profile: agent.fidelity,
            to_profile: target,
            location: agent.location.clone(),
            route_progress,
            tick,
            active_intent_id,
            reservations,
            execution_epoch: new_lease.epoch,
        };
        agent.fidelity = target;
        agent.fidelity_since_tick = tick;
        self.transitions.push(cp.clone());
        Ok(cp)
    }

    /// The leases as a checkpoint records them (spec 17: execution epochs): a list of
    /// `{agent_id, executor_id, epoch, active}`, the agent the lease's scope and the executor its holder; and the
    /// cohort ledgers, written when there are any (so a kernel without them keeps its hash). The transitions are
    /// history and are not written.
    pub fn to_value(&self) -> Value {
        let mut v = Value::map([
            (
                "leases",
                Value::List(
                    self.leases
                        .iter()
                        .map(|l| {
                            Value::map([
                                ("agent_id", l.scope.as_str().into()),
                                ("executor_id", l.holder.as_str().into()),
                                ("epoch", (l.epoch as i64).into()),
                                ("active", l.active.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]);
        if !self.cohorts.is_empty() {
            if let Value::Map(m) = &mut v {
                m.insert("cohorts".into(), Value::Map(self.cohorts.iter().map(|(id, c)| (id.clone(), c.to_value())).collect()));
            }
        }
        v
    }
}
