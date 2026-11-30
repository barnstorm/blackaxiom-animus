//! Simulation fidelity profiles, execution lease fencing, safe checkpoint conversion,
//! and conserved-quantity aggregate cohorts (spec 12, V-011, V-012, V-013).

use crate::types::{AgentRecord, FidelityProfile};
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use std::collections::BTreeMap;

/// Revocable execution lease with monotonic fencing epoch (spec 12.2, V-012).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionLease {
    pub agent_id: String,
    pub executor_id: String,
    pub epoch: u64,
    pub active: bool,
}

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
            let base = total / n;
            let rem = (total % n) as usize;
            for (idx, (_, alloc, _)) in out.iter_mut().enumerate() {
                let extra = if (idx + len - offset) % len < rem { 1 } else { 0 };
                alloc.insert(res.clone(), base + extra);
            }
        }
        out
    }
}

/// Manages execution leases, hysteresis, minimum residence time, and 9-step fidelity transitions.
#[derive(Clone, Debug)]
pub struct FidelityManager {
    pub min_residence_ticks: Tick,
    pub leases: BTreeMap<String, ExecutionLease>,
    pub cohorts: BTreeMap<String, AggregateCohort>,
    pub transitions: Vec<FidelityCheckpoint>,
}

impl Default for FidelityManager {
    fn default() -> Self {
        FidelityManager {
            min_residence_ticks: 0,
            leases: BTreeMap::new(),
            cohorts: BTreeMap::new(),
            transitions: Vec::new(),
        }
    }
}

impl FidelityManager {
    pub fn new(min_residence_ticks: Tick) -> Self {
        FidelityManager { min_residence_ticks, ..Self::default() }
    }

    /// Grants or initializes an execution lease for `agent_id`.
    pub fn grant_lease(&mut self, agent_id: &str, executor_id: &str) -> ExecutionLease {
        let next_epoch = self.leases.get(agent_id).map_or(1, |l| l.epoch + 1);
        let lease = ExecutionLease {
            agent_id: agent_id.into(),
            executor_id: executor_id.into(),
            epoch: next_epoch,
            active: true,
        };
        self.leases.insert(agent_id.into(), lease.clone());
        lease
    }

    /// Validates that an executor command carries the current active execution epoch (V-012).
    pub fn validate_epoch(&self, agent_id: &str, executor_id: &str, epoch: u64) -> Result<()> {
        let Some(l) = self.leases.get(agent_id) else {
            return Err(NexusError::new(ErrorCode::NotAuthorised, format!("no execution lease for {agent_id}")));
        };
        if !l.active || l.executor_id != executor_id || l.epoch != epoch {
            return Err(NexusError::new(
                ErrorCode::NotAuthorised,
                format!("stale or revoked execution lease for {agent_id}: expected {}@e{}, got {executor_id}@e{epoch}", l.executor_id, l.epoch),
            ));
        }
        Ok(())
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
        // Revoke previous lease before granting replacement (AUTH-007, spec 12.2 step 5)
        if let Some(old) = self.leases.get_mut(&agent.agent_id) {
            old.active = false;
        }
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

    pub fn to_value(&self) -> Value {
        Value::map([
            (
                "leases",
                Value::List(
                    self.leases
                        .values()
                        .map(|l| {
                            Value::map([
                                ("agent_id", l.agent_id.as_str().into()),
                                ("executor_id", l.executor_id.as_str().into()),
                                ("epoch", (l.epoch as i64).into()),
                                ("active", l.active.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("transition_count", (self.transitions.len() as i64).into()),
        ])
    }
}
