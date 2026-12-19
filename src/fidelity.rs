//! Simulation fidelity profiles, execution lease fencing, safe checkpoint conversion,
//! and conserved-quantity aggregate cohorts (spec 12, V-011, V-012, V-013).

use crate::types::{AgentRecord, FidelityProfile};
use nexus::provider::{Lease, LeaseManager};
use nexus::Shared;
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Policy governing whether cohort expansion restores exact per-member allocations or performs
/// seeded statistical redistribution (addendum A10; BA-CAR-001 AN-10.T4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregationPolicy {
    /// Safe default: retain and restore exact per-member allocations across contraction/expansion.
    ExactPreservation,
    /// Explicitly permits seeded Euclidean redistribution of conserved totals across unprotected members.
    StatisticalRedistribution,
}

impl Default for AggregationPolicy {
    fn default() -> Self {
        AggregationPolicy::ExactPreservation
    }
}

impl AggregationPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            AggregationPolicy::ExactPreservation => "exact_preservation",
            AggregationPolicy::StatisticalRedistribution => "statistical_redistribution",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "exact_preservation" => Some(AggregationPolicy::ExactPreservation),
            "statistical_redistribution" => Some(AggregationPolicy::StatisticalRedistribution),
            _ => None,
        }
    }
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
/// contraction and seeded deterministic expansion (spec 12.2, V-013; A10; AN-10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateCohort {
    pub cohort_id: String,
    pub member_ids: Vec<String>,
    pub conserved_totals: BTreeMap<String, i64>,
    pub member_obligations: BTreeMap<String, Vec<String>>,
    /// Reconstruction policy (AN-10.T4): defaults to `ExactPreservation`.
    pub policy: AggregationPolicy,
    /// Protected subjects excluded from lossy redistribution (AN-10.T2).
    pub protected_members: BTreeSet<String>,
    /// Exact per-member allocations retained for `ExactPreservation` cohorts and for all `protected_members`.
    pub retained_allocations: BTreeMap<String, BTreeMap<String, i64>>,
    /// Individual attributes retained for protected subjects across contraction/expansion cycles (AN-10.T2).
    pub protected_attributes: BTreeMap<String, BTreeMap<nexus::Text, Value>>,
    /// Each member's profile and executor before the contraction (spec 12.2: "If conversion fails ... restore the
    /// previous profile with a new lease"): what `AnimusKernel::revert_contraction` gives back. Filled by
    /// `AnimusKernel::contract_cohort`; a member it does not name goes back to `Individual` under the default executor.
    pub previous: BTreeMap<String, (FidelityProfile, String)>,
}

impl AggregateCohort {
    /// Contracts individual agent resource ledgers into an aggregate cohort using the safe default
    /// `AggregationPolicy::ExactPreservation` (no lossy redistribution unless explicitly configured).
    pub fn contract(
        cohort_id: &str,
        members: &[(String, BTreeMap<String, i64>, Vec<String>)],
    ) -> Result<Self> {
        Self::contract_with_policy(cohort_id, members, AggregationPolicy::ExactPreservation)
    }

    /// Contracts individual agent resource ledgers under an explicit [`AggregationPolicy`] (AN-10.T4).
    pub fn contract_with_policy(
        cohort_id: &str,
        members: &[(String, BTreeMap<String, i64>, Vec<String>)],
        policy: AggregationPolicy,
    ) -> Result<Self> {
        Self::contract_with_protected(cohort_id, members, policy, BTreeSet::new(), BTreeMap::new())
    }

    /// Contracts individual agent resource ledgers with explicit [`AggregationPolicy`] and protected subjects
    /// whose individual attributes, ownership, and obligations are retained losslessly (AN-10.T2, AN-10.T4).
    /// A total that does not fit an `i64` is refused (`InvalidSchema`), never wrapped: a declared quantity is
    /// conserved exactly or the contraction does not happen (spec 12.2: "Conserve declared quantities during
    /// expansion and contraction"; BA-CAR-001 AN-10.T1).
    pub fn contract_with_protected(
        cohort_id: &str,
        members: &[(String, BTreeMap<String, i64>, Vec<String>)],
        policy: AggregationPolicy,
        protected_members: BTreeSet<String>,
        protected_attributes: BTreeMap<String, BTreeMap<nexus::Text, Value>>,
    ) -> Result<Self> {
        let mut member_ids = Vec::new();
        let mut conserved_totals: BTreeMap<String, i64> = BTreeMap::new();
        let mut member_obligations: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut retained_allocations: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        for (id, resources, obligations) in members {
            member_ids.push(id.clone());
            for (r, q) in resources {
                let total = conserved_totals.entry(r.clone()).or_insert(0);
                *total = total.checked_add(*q).ok_or_else(|| overflow(cohort_id, r))?;
            }
            if !obligations.is_empty() {
                member_obligations.insert(id.clone(), obligations.clone());
            }
            if policy == AggregationPolicy::ExactPreservation || protected_members.contains(id) {
                retained_allocations.insert(id.clone(), resources.clone());
            }
        }
        member_ids.sort();
        Ok(AggregateCohort {
            cohort_id: cohort_id.into(),
            member_ids,
            conserved_totals,
            member_obligations,
            policy,
            protected_members,
            retained_allocations,
            protected_attributes,
            previous: BTreeMap::new(),
        })
    }

    /// The ledger as a snapshot writes it (spec 17; A12: identities, obligations, policy, protected state, and exact allocations).
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("cohort_id".into(), self.cohort_id.as_str().into());
        m.insert("member_ids".into(), Value::List(self.member_ids.iter().map(|s| s.as_str().into()).collect()));
        m.insert("conserved_totals".into(), Value::Map(self.conserved_totals.iter().map(|(r, q)| (r.into(), (*q).into())).collect()));
        m.insert(
            "member_obligations".into(),
            Value::Map(self.member_obligations.iter().map(|(id, obligations)| (id.into(), Value::List(obligations.iter().map(|s| s.as_str().into()).collect()))).collect()),
        );
        m.insert("policy".into(), self.policy.as_str().into());
        if !self.protected_members.is_empty() {
            m.insert("protected_members".into(), Value::List(self.protected_members.iter().map(|s| s.as_str().into()).collect()));
        }
        if !self.retained_allocations.is_empty() {
            m.insert(
                "retained_allocations".into(),
                Value::Map(
                    self.retained_allocations
                        .iter()
                        .map(|(id, alloc)| (id.into(), Value::Map(alloc.iter().map(|(r, q)| (r.into(), (*q).into())).collect())))
                        .collect(),
                ),
            );
        }
        if !self.previous.is_empty() {
            m.insert(
                "previous".into(),
                Value::Map(self.previous.iter().map(|(id, (p, e))| (id.into(), Value::map([("profile", p.as_str().into()), ("executor", e.as_str().into())]))).collect()),
            );
        }
        if !self.protected_attributes.is_empty() {
            m.insert(
                "protected_attributes".into(),
                Value::Map(
                    self.protected_attributes
                        .iter()
                        .map(|(id, attrs)| (id.into(), Value::Map(attrs.clone().into())))
                        .collect(),
                ),
            );
        }
        Value::Map(m.into())
    }

    pub fn from_value(v: &Value) -> Option<Self> {
        let strings = |k: &str| v.get(k).and_then(Value::as_list).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let retained_allocations: BTreeMap<String, BTreeMap<String, i64>> = v
            .get("retained_allocations")
            .and_then(Value::as_map)
            .map(|m| {
                m.iter()
                    .filter_map(|(id, av)| {
                        let alloc = av.as_map()?.iter().filter_map(|(r, q)| q.as_int().map(|q| (r.into(), q))).collect();
                        Some((id.into(), alloc))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // A ledger names its policy, one this kernel knows: a missing or unknown policy is not read as either, since
        // which one decides whether a member's holdings may be redistributed (BA-CAR-001 AN-10.T4).
        let policy = v.get("policy").and_then(Value::as_str).and_then(AggregationPolicy::parse)?;
        let protected_members: BTreeSet<String> = v
            .get("protected_members")
            .and_then(Value::as_list)
            .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let protected_attributes: BTreeMap<String, BTreeMap<nexus::Text, Value>> = v
            .get("protected_attributes")
            .and_then(Value::as_map)
            .map(|m| m.iter().filter_map(|(id, av)| Some((id.into(), av.as_map()?.clone()))).collect())
            .unwrap_or_default();
        // A ledger from before it kept the previous profiles names none; one that names a profile this kernel does not
        // know does not read.
        let mut previous = BTreeMap::new();
        for (id, p) in v.get("previous").and_then(Value::as_map).into_iter().flatten() {
            let profile = FidelityProfile::parse(p.get("profile")?.as_str()?)?;
            previous.insert(id.to_string(), (profile, p.get("executor")?.as_str()?.to_string()));
        }
        Some(AggregateCohort {
            previous,
            cohort_id: v.get("cohort_id")?.as_str()?.to_string(),
            member_ids: strings("member_ids"),
            conserved_totals: v.get("conserved_totals").and_then(Value::as_map).map(|m| m.iter().filter_map(|(r, q)| q.as_int().map(|q| (r.into(), q))).collect()).unwrap_or_default(),
            member_obligations: v
                .get("member_obligations")
                .and_then(Value::as_map)
                .map(|m| m.iter().filter_map(|(id, l)| l.as_list().map(|l| (id.into(), l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))).collect())
                .unwrap_or_default(),
            policy,
            protected_members,
            retained_allocations,
            protected_attributes,
        })
    }

    /// Whether the ledger holds what its policy needs to give every member back (addendum A10: "An aggregate
    /// ledger must preserve individual obligations and conserved quantities. If individual detail cannot be
    /// reconstructed exactly, declare the reconstruction policy and retained information"). Under
    /// `ExactPreservation` every member has a retained allocation and the retained allocations sum to each
    /// conserved total. Under `StatisticalRedistribution` every protected member has one. `Err` says what is
    /// missing.
    pub fn check(&self) -> std::result::Result<(), String> {
        let exact = self.policy == AggregationPolicy::ExactPreservation;
        for id in self.member_ids.iter().filter(|id| exact || self.protected_members.contains(*id)) {
            if !self.retained_allocations.contains_key(id) {
                return Err(format!("cohort {} retains no allocation for {id}", self.cohort_id));
            }
        }
        if exact {
            for (resource, total) in &self.conserved_totals {
                let retained = self.retained_allocations.values().filter_map(|a| a.get(resource)).try_fold(0i64, |acc, q| acc.checked_add(*q));
                let Some(retained) = retained else {
                    return Err(format!("cohort {} retains more {resource} than an i64 holds", self.cohort_id));
                };
                if retained != *total {
                    return Err(format!("cohort {} retains {retained} of {resource} and declares {total}", self.cohort_id));
                }
            }
        }
        Ok(())
    }

    /// Expands the cohort back into per-member allocations, conserving every declared quantity exactly (V-013).
    /// Under `ExactPreservation`, restores retained per-member allocations without redistribution: a member with
    /// nothing retained is given nothing, never a share by seed (`check` says when a ledger is in that state).
    /// Under `StatisticalRedistribution`, preserves protected members' exact ownership and redistributes only
    /// the remaining pool across unprotected members using seeded Euclidean division (AN-10.T2, AN-10.T4).
    ///
    /// Every sum is checked: a pool that does not fit an `i64` is refused (`InvalidSchema`) rather than wrapped.
    pub fn expand(&self, seed: u64) -> Result<Vec<(String, BTreeMap<String, i64>, Vec<String>)>> {
        if self.member_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<(String, BTreeMap<String, i64>, Vec<String>)> = self
            .member_ids
            .iter()
            .map(|id| (id.clone(), BTreeMap::new(), self.member_obligations.get(id).cloned().unwrap_or_default()))
            .collect();

        if self.policy == AggregationPolicy::ExactPreservation {
            for (id, alloc, _) in &mut out {
                if let Some(exact) = self.retained_allocations.get(id) {
                    *alloc = exact.clone();
                } else {
                    for res in self.conserved_totals.keys() {
                        alloc.insert(res.clone(), 0);
                    }
                }
            }
            return Ok(out);
        }

        // StatisticalRedistribution: protected members keep their exact retained allocations;
        // unprotected members share the remaining conserved pool via seeded Euclidean division.
        let mut unprotected_indices: Vec<usize> = Vec::new();
        for (idx, (id, alloc, _)) in out.iter_mut().enumerate() {
            if self.protected_members.contains(id) {
                if let Some(exact) = self.retained_allocations.get(id) {
                    *alloc = exact.clone();
                }
            } else {
                unprotected_indices.push(idx);
            }
        }
        if unprotected_indices.is_empty() {
            return Ok(out);
        }
        let ulen = unprotected_indices.len();
        let n = ulen as i64;
        let offset = (seed % (n as u64)) as usize;
        for (res, &total) in &self.conserved_totals {
            let protected_sum = self
                .protected_members
                .iter()
                .filter_map(|id| self.retained_allocations.get(id).and_then(|m| m.get(res)))
                .try_fold(0i64, |acc, q| acc.checked_add(*q))
                .ok_or_else(|| overflow(&self.cohort_id, res))?;
            let pool = total.checked_sub(protected_sum).ok_or_else(|| overflow(&self.cohort_id, res))?;
            let base = pool.div_euclid(n);
            let rem = pool.rem_euclid(n) as usize;
            for (pos, &member_idx) in unprotected_indices.iter().enumerate() {
                let extra = if (pos + ulen - offset) % ulen < rem { 1 } else { 0 };
                out[member_idx].1.insert(res.clone(), base + extra);
            }
        }
        Ok(out)
    }
}

/// A conserved quantity whose sum does not fit an `i64`.
fn overflow(cohort_id: &str, resource: &str) -> NexusError {
    NexusError::new(ErrorCode::InvalidSchema, format!("cohort {cohort_id}: the total of {resource} does not fit an i64"))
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
    ///
    /// The leases, the ledgers and the history are each shared with the copy a prepared transaction keeps, and copied
    /// only by a tick that writes them: most ticks change nobody's fidelity, and there is a lease for every actor.
    pub leases: Shared<LeaseManager>,
    /// Cohort ledgers (spec 12.2): state, saved with the snapshot and part of the hashed state.
    pub cohorts: Shared<BTreeMap<String, AggregateCohort>>,
    /// Every transition made, newest last: history, not state. Each is published as a kernel event (spec 12.2 step 9),
    /// nothing reads a checkpoint back once its transition is done, and the list is not bounded; so it is not saved
    /// and not hashed, and a restored kernel's state hash equals the saved one's after a transition.
    pub transitions: Shared<Vec<FidelityCheckpoint>>,
}

impl Default for FidelityManager {
    fn default() -> Self {
        FidelityManager {
            min_residence_ticks: 0,
            leases: LeaseManager::new().into(),
            cohorts: Shared::default(),
            transitions: Shared::default(),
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
                m.insert("cohorts".into(), Value::Map(self.cohorts.iter().map(|(id, c)| (id.into(), c.to_value())).collect()));
            }
        }
        v
    }
}
