//! Replaceable runtime module loader (spec 5.1) and reference Faction/Task assignment module (spec 14.2).

use crate::types::AgentRecord;
use nexus::{ErrorCode, NexusError, Result, Tick, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Module metadata declaring capabilities, schema version, and initialization dependencies (spec 5.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelModuleManifest {
    pub id: String,
    pub version: String,
    pub required_capabilities: BTreeSet<String>,
    pub optional_capabilities: BTreeSet<String>,
    pub state_schema_version: i64,
    pub dependencies: Vec<String>,
    pub priority: i64,
}

pub trait KernelModule {
    fn manifest(&self) -> KernelModuleManifest;
    fn initialize(&mut self) -> Result<()> {
        Ok(())
    }
    fn on_tick(&mut self, _tick: Tick) -> Result<()> {
        Ok(())
    }
    fn export_state(&self) -> Value {
        Value::Null
    }
    fn restore_state(&mut self, _state: &Value) -> Result<()> {
        Ok(())
    }
    fn boxed_clone(&self) -> Box<dyn KernelModule>;
}

/// Loads replaceable runtime modules in dependency order, rejecting missing capabilities,
/// duplicate IDs, missing dependencies, and cyclic initialization graphs (spec 5.1).
pub struct KernelModuleLoader;

impl KernelModuleLoader {
    pub fn load(
        modules: Vec<Box<dyn KernelModule>>,
        available_caps: &BTreeSet<String>,
    ) -> Result<Vec<Box<dyn KernelModule>>> {
        let mut by_id: BTreeMap<String, (Box<dyn KernelModule>, KernelModuleManifest)> = BTreeMap::new();
        for m in modules {
            let man = m.manifest();
            if by_id.contains_key(&man.id) {
                return Err(NexusError::new(ErrorCode::DuplicateConflict, format!("duplicate kernel module {}", man.id)));
            }
            for cap in &man.required_capabilities {
                if !available_caps.contains(cap) {
                    return Err(NexusError::new(
                        ErrorCode::MissingCapability,
                        format!("module {} requires missing capability {cap}", man.id),
                    ));
                }
            }
            by_id.insert(man.id.clone(), (m, man));
        }
        for (id, (_, man)) in &by_id {
            for dep in &man.dependencies {
                if !by_id.contains_key(dep) {
                    return Err(NexusError::new(
                        ErrorCode::UnknownReference,
                        format!("module {id} depends on missing module {dep}"),
                    ));
                }
            }
        }
        let mut done: BTreeSet<String> = BTreeSet::new();
        let mut order: Vec<String> = Vec::new();
        while done.len() < by_id.len() {
            let mut ready: Vec<&KernelModuleManifest> = by_id
                .values()
                .map(|(_, man)| man)
                .filter(|man| !done.contains(&man.id) && man.dependencies.iter().all(|d| done.contains(d)))
                .collect();
            if ready.is_empty() {
                let stuck: Vec<&str> = by_id.keys().filter(|k| !done.contains(*k)).map(String::as_str).collect();
                return Err(NexusError::new(
                    ErrorCode::InvalidSchema,
                    format!("cyclic kernel module initialization dependency among {}", stuck.join(", ")),
                ));
            }
            ready.sort_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
            let next = ready[0].id.clone();
            done.insert(next.clone());
            order.push(next);
        }
        let mut ordered = Vec::with_capacity(order.len());
        for id in order {
            let (mut m, _) = by_id.remove(&id).unwrap();
            m.initialize()?;
            ordered.push(m);
        }
        Ok(ordered)
    }
}

// ---------------------------------------------------------------- Reference Faction & Task Assignment Module (spec 14.2)

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactionTask {
    pub task_id: String,
    pub faction_id: String,
    pub required_capabilities: BTreeSet<String>,
    pub capacity: usize,
    pub reward: i64,
    pub deadline_tick: Tick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskAssignment {
    pub task_id: String,
    pub agent_id: String,
    pub score: i64,
    pub lease_expires_tick: Tick,
}

/// Deterministic matching of faction tasks to eligible members scored by reward, travel cost,
/// and existing obligations (spec 14.2). A member's existing obligations are the intents it has open, as the
/// kernel counts them (`AnimusKernel::open_intent_counts`): each costs it 50.
pub fn assign_tasks<'a>(
    tasks: &[FactionTask],
    agents: impl IntoIterator<Item = (&'a String, &'a AgentRecord)>,
    travel_costs: &BTreeMap<(String, String), i64>,
    open_intents: &BTreeMap<String, usize>,
    now: Tick,
) -> Vec<TaskAssignment> {
    let agents: Vec<&AgentRecord> = agents.into_iter().map(|(_, a)| a).collect();
    let mut assignments = Vec::new();
    let mut assigned_agents: BTreeSet<String> = BTreeSet::new();
    let mut sorted_tasks: Vec<&FactionTask> = tasks.iter().collect();
    sorted_tasks.sort_by(|a, b| b.reward.cmp(&a.reward).then(a.task_id.cmp(&b.task_id)));

    for task in sorted_tasks {
        let mut candidates: Vec<(i64, String)> = agents
            .iter()
            .filter(|a| {
                !assigned_agents.contains(&a.agent_id)
                    && a.memberships.contains(&task.faction_id)
                    && task.required_capabilities.iter().all(|c| a.capabilities.contains(c))
            })
            .map(|a| {
                let travel = travel_costs.get(&(a.agent_id.clone(), task.task_id.clone())).copied().unwrap_or(0);
                let obligations = (open_intents.get(&a.agent_id).copied().unwrap_or(0) as i64) * 50;
                let score = task.reward - travel - obligations;
                (score, a.agent_id.clone())
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for (score, agent_id) in candidates.into_iter().take(task.capacity) {
            assigned_agents.insert(agent_id.clone());
            assignments.push(TaskAssignment {
                task_id: task.task_id.clone(),
                agent_id,
                score,
                lease_expires_tick: task.deadline_tick.max(now + 1),
            });
        }
    }
    assignments
}
