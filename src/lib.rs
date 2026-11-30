//! ANIMUS: persistent autonomous agent middleware kernel.
//!
//! Depends only on `blackaxiom-nexus` and `blackaxiom-oracle`.
//! Never links to a game engine or internal world simulation (ARC-001, ARC-002).

pub mod abi;
pub mod agency;
pub mod beliefs;
pub mod content;
pub mod fidelity;
pub mod kernel;
pub mod modules;
pub mod motivation;
pub mod scenario;
pub mod types;
pub mod world_provider;

pub use agency::{
    ActivityInstance, ActivityStatus, AdaptationEngine, AdaptationRule, AssignmentRecord,
    AssignmentStatus, CalibrationFixture, CalibrationReport, CalibrationSample, CollectiveAgent,
    RoutineDef,
};
pub use beliefs::{Belief, BeliefStore, InferenceRule, Observation};
pub use content::{AgentPackage, AgentSpec, ContentIssue, InitialBelief};
pub use fidelity::{AggregateCohort, ExecutionLease, FidelityCheckpoint, FidelityManager};
pub use kernel::{AnimusKernel, HostAdapter, KernelConfig, KernelEvent, KernelInspector, ScheduledEvent, TradeCoordinator};
pub use modules::{assign_tasks, FactionTask, KernelModule, KernelModuleLoader, KernelModuleManifest, TaskAssignment};
pub use motivation::{validate_action_dag, ActivePlan, AgentActionDef, GoalDef, NeedRule};
pub use types::{
    ActionIntent, ActionOutcome, AgentLifecycle, AgentRecord, ClockAuthority, DeploymentMode,
    FidelityProfile, InstanceState, IntentStatus, SyncMode,
};
pub use world_provider::{ReferenceGraphWorld, WorldEvent, WorldFact, WorldProvider, WorldSnapshot};
