# BlackAxiom ANIMUS

**What it is for.** ANIMUS provides persistent agency: what an actor believes, needs, wants, plans and is doing. It is independent of how the environment is represented (a graph, a grid, continuous space, or none) and of how actions are carried out (an abstract executor or an embodied one in a host). It is not only character AI: an actor is anything that does things. ANIMUS does not own the truth about the world; it holds beliefs and asks a provider for facts. How the packages divide the work: [BlackAxiom architecture](https://github.com/barnstorm/blackaxiom-nexus/blob/main/ARCHITECTURE.md).

Persistent autonomous agent middleware kernel (beliefs, motivations, GOAP planning, reliable execution, variable fidelity, cross-authority trade coordination, and C ABI `include/animus_sdk.h`).

Depends only on `blackaxiom-nexus` and `blackaxiom-oracle`. Never links to EDICT, OMEN, or any game engine (`ARC-001`, `ARC-002`).

```
cargo test                                   # 13 suites (V-001..V-022 + Addendum 01 AN-V023..AN-V044)
cargo build --release                        # builds rlib + cdylib (include/animus_sdk.h)
cargo run --release --bin animus -- scenario
cargo run --release --bin animus -- bench 1000
```

## Implemented (full specification coverage)

- **Core Kernel & Lifecycle (`animus::kernel`, `animus::types`)**: Instance lifecycle (`CREATED`, `READY`, `RUNNING`, `PAUSED`, `DRAINING`, `STOPPED`, `FAILED`), 10-step update cycle, authority map rejecting overlapping ownership (`V-004`), `Observation` read-only mode (`V-003`), external clock & strict watermark enforcement (`V-018`), bounded queue backpressure (`V-021`), provider failure isolation (`V-017`), event-gap resynchronization (`V-016`), read-only `KernelInspector`, and `HostAdapter` portability (`V-019`).
- **Perception, Beliefs & Inference (`animus::beliefs`)**: Strict separation of authoritative world state from agent beliefs (`V-005`), confidence corroboration & conflict reconciliation, expiry/decay, bounded episodic memory, and cycle-safe `InferenceRule` evaluation.
- **Motivation & Planning (`animus::motivation`)**: Linear `NeedRule` updates with threshold-crossing calculation, utility `GoalDef` selection with hysteresis & minimum commitment, GOAP planning via `oracle::algorithms::GoapSearch` (`V-006`, `V-007`), and dependency-tracked `ActivePlan` invalidation.
- **Reliable Execution & World Provider (`animus::world_provider`, `animus::kernel`)**: `WorldProvider` contract + standalone `ReferenceGraphWorld` with atomic reservations (`V-008`), durable operation journal, idempotent terminal outcomes (`V-009`), timeout reconciliation (`V-010`), and two-phase `TradeCoordinator` with compensation (`V-022`).
- **Variable Fidelity (`animus::fidelity`)**: `FidelityManager` with hysteresis, pins, 9-step safe transitions (`V-011`), monotonic `ExecutionLease` epoch fencing (`V-012`), and conserved-quantity `AggregateCohort` contraction/expansion (`V-013`).
- **Addendum 01 (`animus::agency`, `animus::modules`)**: Persistent `ActivityInstance` with confirmed progress, urgent interrupt/resume without repeating work, recurring `RoutineDef` with idempotent occurrence keys, `CollectiveAgent` & `AssignmentRecord` with unauthorized/cyclic delegation rejection, bounded idempotent `AdaptationEngine`, `CalibrationFixture` exact-invariant + tolerance checks, `KernelModuleLoader` with cycle rejection, and same-tick provisional `prepare`/`commit`/`abort`.
- **Persistence, Replay, C ABI & Reference Scenario (`animus::abi`, `animus::scenario`, `include/animus_sdk.h`)**: Checksummed snapshots & restore (`V-015`), deterministic canonical hashing (`V-014`), full `al_*` C ABI (`V-020`), and the §21 14-step reference scenario.
