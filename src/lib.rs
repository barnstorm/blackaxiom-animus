//! ANIMUS: persistent autonomous agent middleware kernel.
//!
//! Depends only on `blackaxiom-nexus` (decision D1 (a): the reference algorithms are its own copy).
//! Never links to a game engine or internal world simulation (ARC-001, ARC-002).

pub mod abi;
pub mod agency;
pub mod beliefs;
pub mod content;
pub mod decision;
pub mod reference;
pub mod rest;
pub mod subjects;
pub mod rows;
pub mod plan;
pub mod fidelity;
pub mod journal;
pub mod kernel;
pub mod learning;
pub mod calibration;
pub(crate) mod choice;
pub use choice::{Basis, Explanations};
pub mod compiled;
pub mod life;
pub mod modules;
pub mod motivation;
pub mod nexus_world;
pub mod scenario;
pub mod types;
pub mod vocabulary;
pub mod world_provider;

pub use agency::{
    ActivityInstance, ActivityStatus, AdaptationEngine, AdaptationRule, AssignmentRecord,
    AssignmentStatus, CalibrationFixture, CalibrationReport, CalibrationSample, CollectiveAgent,
    RoutineDef,
};
pub use beliefs::{Belief, BeliefDecayRule, BeliefStore, InferenceRule, Observation, PerceptionRecipients, PerceptionRule, PerceptionSource, Repeat};
pub use content::{ActivityDefinition, AgentPackage, AgentSpec, AmbiguousProfile, ContentIssue, DecisionProfile, InitialBelief, RoutineSpec, StageSetting};
pub use decision::{ActionCandidate, DecisionAnswer, DecisionPoint, DecisionRequest, GoalCandidate, RelationshipSummaries, REFERENCE_PROVIDER};
pub use reference::{plan_goap, GoapAction, GoapOutcome, GoapState, UtilityCandidate, UtilityEvaluator, UtilityRanking};
pub use fidelity::{AggregateCohort, FidelityCheckpoint, FidelityManager};
pub use life::{affordance_perception, CollectiveDef, FidelityPolicy, FidelityRule, ObservationDetail, ProfileSettings, DEFAULT_EXECUTOR};
pub use journal::{EventLog, IntentJournal};
pub use learning::LearningRule;
pub use kernel::{AnimusKernel, ContentIdentity, HostAdapter, KernelConfig, KernelEvent, KernelInspector, ScheduledEvent, TradeCoordinator, CHECKPOINT_VERSION, SCHEMA_VERSION};
pub use modules::{assign_tasks, FactionTask, KernelModule, KernelModuleLoader, KernelModuleManifest, TaskAssignment};
pub use motivation::{plan_verdict, split_grounded, validate_action_dag, PlanVerdict, ActionParam, ActivePlan, AgentActionDef, ArchetypeProfile, GoalDef, NeedRule, UtilityBreakdown, UtilityInput, UtilityTerm};
pub use types::{
    ActionIntent, ActionOutcome, AgentLifecycle, AgentRecord, ClockAuthority, DeploymentMode,
    FidelityProfile, InstanceState, IntentStatus, SyncMode,
};
pub use vocabulary::{builtin_vocabulary, reference_world_vocabulary, REFERENCE_WORLD_OWNER, TOPOLOGY_OWNER, VOCABULARY_OWNER, VOCABULARY_VERSION};
pub use nexus_world::NexusWorld;
pub use world_provider::{Location, ReferenceGraphWorld, RouteEstimate, WorldFact, WorldProvider, WorldSnapshot};

mod sensors;
