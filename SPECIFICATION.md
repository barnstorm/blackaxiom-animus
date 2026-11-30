# A-Life Middleware Engine

## System architecture and implementation specification

**Version:** 0.1 | **Status:** Proposed implementation baseline

## 1. Purpose

Build a portable simulation engine that produces persistent autonomous behavior in a changing world. The engine must operate independently of a game engine, a rendering system, and a world simulation implementation.

The engine must support individual agents, groups, goals, actions, knowledge, relationships, resource transactions, and changes in simulation detail. It must support worlds that run without a player or a graphical interface.

Use short instructions, defined terms, active voice, and one requirement per statement. In this document, **must** identifies a required behavior. **Should** identifies a preferred behavior. **May** identifies an optional behavior. Requirement identifiers are stable. Examples specify test domains, not required game content.

## 2. System boundary

### 2.1 Components

The system has four independent roles:

| Role | Function |
|---|---|
| A-Life kernel | Select goals, plan actions, schedule work, and maintain agent state. |
| World provider | Maintain or expose authoritative world state and world rules. |
| Action executor | Execute an action at a specified simulation detail. |
| Host adapter | Connect a host application to the kernel, providers, and executors. |

A deployment can combine these roles in one process. A deployment can distribute these roles across processes or machines. The interfaces remain the same at each deployment boundary.

```mermaid
flowchart TD
    H[Host application] <--> A[Host adapter]
    A <--> K[A-Life kernel]
    K <--> W[World provider interface]
    K <--> E[Action executor interface]
    W <--> P[Internal or external world simulation]
    E <--> X[Abstract or embodied executor]
    X <--> H
    X <--> P
    K <--> S[Persistence and telemetry]
```

### 2.2 Independence requirements

- ARC-001: The kernel must compile and run without a game engine dependency.
- ARC-002: The kernel must run without an internal world simulation.
- ARC-003: The kernel must access world state through the world provider interface.
- ARC-004: The kernel must support an optional reference world provider for standalone operation.
- ARC-005: The kernel must not require a player, a camera, a coordinate system, a mesh, or a navigation mesh.
- ARC-006: The kernel must support multiple world providers in one deployment.
- ARC-007: The kernel must support multiple executor implementations for each action type.
- ARC-008: The kernel must not require a network connection for an in-process deployment.
- ARC-009: A host adapter must not contain the only implementation of an agent decision rule.
- ARC-010: The kernel must support multiple isolated simulation instances.

### 2.3 Deployment modes

| Mode | World authority | Action execution |
|---|---|---|
| Headless | Reference world provider | Abstract executors |
| Integrated | Host or internal provider | Host and abstract executors |
| External world | Separate world simulation | Provider or independent executors |
| Distributed | Partitioned world services | Local and remote executors |
| Observation | External world simulation | Disabled; emit proposed actions only |

In observation mode, the kernel must not issue state-changing commands. It must identify proposals as uncommitted.

## 3. Terms and data conventions

| Term | Definition |
|---|---|
| Agent | A record that can select or receive a goal and request an action. |
| Entity | An identified record in a provider or kernel namespace. |
| Fact | A typed assertion about a subject at a specified time and revision. |
| Belief | A fact or inference available to an agent, with provenance and uncertainty. |
| Affordance | An action opportunity exposed by a provider, entity, or location. |
| Goal | A desired condition or a defined ongoing activity. |
| Action | A declared operation with conditions, effects, and execution rules. |
| Intent | A request to perform an action with specified parameters. |
| Outcome | The authoritative result of an attempted action. |
| Plan | An ordered or dependency-linked set of proposed actions. |
| Provider | A component that exposes state, rules, or services through a contract. |
| Revision | A value that identifies a version of state in an authority scope. |
| Fidelity | The selected representation and execution detail for an agent or activity. |
| Logical time | The time value that orders simulation events. |
| Lease | A revocable right to execute or control a specified operation for a defined interval. |

Use opaque, stable identifiers. Use a provider namespace and an entity identifier to reference an external entity. Do not use memory addresses or host object handles as persistent identifiers.

Use signed 64-bit integer logical ticks. Configure the tick duration at instance creation. Use explicit units for time, quantities, distance, and rate. Use fixed-point arithmetic for quantities that require exact accounting. Use checked arithmetic. Reject overflow.

Use UTF-8 for text. Use canonical ordering for maps and sets when hashing or serializing deterministic state. Distinguish unknown, absent, false, and zero values.

## 4. Authority and ownership

### 4.1 Authority rules

- AUTH-001: Each mutable state field must have one authoritative owner at a given logical time.
- AUTH-002: The owner must assign revisions to changes in its authority scope.
- AUTH-003: A cache must not become an authoritative owner through a read operation.
- AUTH-004: An executor must not commit an effect to a field that it does not own.
- AUTH-005: The kernel must update its projections from committed outcomes and provider events.
- AUTH-006: The kernel must distinguish predicted effects from committed effects.
- AUTH-007: An authority transfer must revoke the previous execution lease before it grants a replacement lease.

### 4.2 Ownership example

| State | Default owner | Alternate owner |
|---|---|---|
| Agent goals and plans | Kernel | External decision provider |
| Agent beliefs | Kernel | External cognition provider |
| Physical transform | World provider | Host physics simulation |
| Health and inventory | World provider | External agent simulation |
| Faction membership | Configured authority | Kernel faction module or external provider |
| Reservations | Resource owner | World provider or dedicated reservation service |
| Logical clock | Configured clock authority | Kernel or external clock service |

Register the ownership map during instance creation. Reject ambiguous ownership. Allow an explicit ownership transfer at a synchronization barrier.

### 4.3 Consistency

Use optimistic concurrency for ordinary operations. Include expected revisions in commands. On a conflict, return the current revision and a conflict code. Re-read the necessary facts. Revalidate the action. Replan only when necessary.

Use atomic transactions for effects that must occur together within one authority. For effects across authorities, use a coordinator with durable reservations, commit records, and compensation rules. Do not assume that two independent providers can commit atomically. An action that requires strict atomicity must use a provider that advertises this capability or a shared transaction coordinator.

## 5. Core runtime

### 5.1 Runtime services

Implement these services as replaceable modules:

1. Instance registry and configuration.
2. Entity and agent registry.
3. Clock and event scheduler.
4. Provider registry and capability negotiation.
5. Fact projection and belief store.
6. Goal evaluator and planner.
7. Action registry and execution coordinator.
8. Reservation and lease coordinator.
9. Fidelity manager.
10. Persistence and replay service.
11. Telemetry and inspection service.

The runtime must expose module interfaces. A module must declare its required capabilities, optional capabilities, state schema version, and initialization order. Reject cyclic initialization dependencies.

### 5.2 Initialization procedure

1. Load the instance configuration.
2. Validate schemas and identifiers.
3. Register providers and executors.
4. Negotiate capabilities and protocol versions.
5. Validate the authority map.
6. Load or create the initial kernel state.
7. Establish a world snapshot and event cursor.
8. Reconcile incomplete operations.
9. Initialize the scheduler.
10. Set the instance status to READY.

Use lifecycle states CREATED, INITIALIZING, READY, RUNNING, PAUSED, DRAINING, STOPPED, and FAILED. Reject operations that are not valid for the current state. Support a graceful drain that stops new intents and records outstanding work before shutdown.

### 5.3 Update cycle

For each logical update:

1. Read provider events through the current time watermark.
2. Apply events to authoritative-state projections.
3. Deliver observations to eligible agents.
4. Update beliefs and internal state.
5. Complete due actions and timers.
6. Apply fidelity transitions at safe boundaries.
7. Evaluate agents with due decision work.
8. Create or revise plans.
9. Validate and dispatch eligible intents.
10. Record state changes, metrics, and the event cursor.

Use a stable ordering key `(tick, phase, priority, source_id, sequence)`. Do not use worker completion order to resolve simultaneous state changes. Process late events according to the configured late-event policy.

## 6. World provider interface

### 6.1 Required contract

The world provider is independent of the host adapter. A provider may represent a detailed physical simulation, a graph, a database, a procedural world, or a remote service.

| Operation | Input | Result |
|---|---|---|
| describe | Protocol version | Capabilities, schemas, authority scopes |
| snapshot | Scope, time constraint | Facts, revision, event cursor, watermark |
| query | Typed query, scope, consistency requirement | Results and revisions |
| subscribe | Filter, start cursor | Ordered event stream |
| validate | Intent, expected revisions | Validity and conflicts |
| submit | Command, idempotency key | Receipt or rejection |
| status | Command identifier | Current status or outcome |
| cancel | Command identifier, reason | Cancellation result |

A read-only provider must implement describe, snapshot, and query. It must advertise that it does not accept commands. If it does not provide subscriptions, the kernel must use snapshot polling and mark observation freshness accordingly.

A command-capable provider must implement submit and status. It must implement validate or provide equivalent atomic validation during submit. A provider that does not support cancel must advertise that capability as unavailable.

### 6.2 Fact representation

```json
{
  "subject": {"provider": "world", "id": "settlement.12"},
  "predicate": "resource.stock",
  "arguments": ["food"],
  "value": {"type": "quantity", "amount": 120000, "unit": "milligram"},
  "effective_tick": 4200,
  "revision": "r932",
  "authority": "world.inventory"
}
```

Validate predicates and argument types against a schema registry. Preserve the provider revision without interpreting it as a global sequence number.

### 6.3 Snapshot and event synchronization

A snapshot must identify the event cursor that corresponds to its state. Resume the event stream strictly after this cursor. Detect missing sequences within each ordered stream. On a gap, suspend operations that depend on affected facts and request a replacement snapshot.

Use a watermark to identify the greatest logical time for which a provider declares its event stream complete. When strict synchronization is enabled, do not advance beyond the minimum required provider watermark. When bounded-staleness synchronization is enabled, enforce the configured maximum age per fact class.

### 6.4 World topology

Expose topology as a service, not a required kernel representation. Support these capability types:

- Semantic locations and containment.
- Connectivity and traversal cost.
- Route estimation and route validation.
- Spatial queries and proximity.
- Environmental conditions.
- Resource availability and interaction opportunities.

A provider can expose a graph, grid, continuous space, hierarchy, or no spatial model. The kernel must treat location and route identifiers as opaque values. A provider may return a distance, duration, risk, or traversal restriction. The planner uses the returned quantities, not a provider-specific geometry.

## 7. Agent state

### 7.1 Agent record

```json
{
  "agent_id": "agent.1001",
  "world_entity": {"provider": "world", "id": "person.44"},
  "archetype": "traveller",
  "components": {
    "needs": {"hunger": 620, "fatigue": 180},
    "capabilities": ["walk", "trade", "gather"],
    "preferences": {"risk_tolerance": 250},
    "memberships": ["group.8"]
  },
  "belief_store_id": "beliefs.1001",
  "current_goal": null,
  "active_intents": [],
  "fidelity": "individual",
  "next_decision_tick": 4210
}
```

Use a component-based store. A component schema must declare field types, units, default values, owner, and persistence rules. Support optional components. Do not require all agents to possess the same needs, sensors, or actions.

### 7.2 Lifecycle

Support creation, activation, suspension, migration, retirement, and destruction. Preserve identity during changes in fidelity. Retain a tombstone for retired identifiers when other records reference them. Do not reuse an identifier within a simulation instance.

## 8. Perception, knowledge, and memory

Separate authoritative world state from agent-accessible information. The decision system must not read hidden world facts unless the agent has an explicit capability that permits the read.

An observation contains a recipient, subject, predicate, value, observation tick, source, confidence, and optional expiry tick. A belief contains the observation or inference provenance and the most recent update tick.

Implement sensor providers for direct perception, messages, public information, and inferred observations. A headless sensor may use abstract visibility rules. An embodied sensor may use host ray queries or other physical tests.

When evidence conflicts, retain the evidence and apply a configured reconciliation rule. Support confidence decay, expiry, bounded episodic memory, and durable relationship summaries. Preserve unknown facts as unknown. A failed query must not create a false belief.

An inference rule must declare its input predicates, output predicate, and confidence calculation. Record its source observations. Prevent cyclic inference from increasing confidence without new evidence.

## 9. Motivation and goal selection

### 9.1 Motivation model

A motivation module computes candidate goals from agent state, beliefs, group commitments, and current obligations. Support internal variables, external requests, emergency conditions, and continuous activities.

Define a need update rule as a bounded function of elapsed logical time and relevant events. Apply changes at scheduled boundaries. For linear needs, calculate the next threshold-crossing time instead of evaluating every tick.

### 9.2 Goal definition

Each goal definition must include an identifier, eligibility predicate, desired state or activity, utility function, priority class, interruption policy, completion predicate, and retry policy.

Compute utility from normalized inputs. Use a configurable weighted sum as the reference implementation:

`utility = urgency + preference + obligation + expected_benefit - estimated_cost - risk`

Clamp the result to the configured range. Define weights and normalization in domain data. Use the agent's beliefs for estimated benefit and risk.

Select the highest-priority eligible goal. Within a priority class, select the highest utility. Resolve equal scores with stable identifiers or a seeded random stream. Use hysteresis, minimum commitment duration, and failure cooldowns to prevent repeated goal switching.

A critical interruption must cancel or suspend only actions that permit interruption. An uninterruptible operation must finish or reach a declared safe boundary before the next conflicting action begins.

## 10. Action model and planning

### 10.1 Action definition

```yaml
id: acquire_food
parameters:
  - {name: source, type: entity_ref}
preconditions:
  - {predicate: agent.can_trade, equals: true}
  - {predicate: belief.source_sells_food, equals: true}
predicted_effects:
  - {predicate: agent.food_available, operation: set, value: true}
cost:
  duration_ticks: 20
  utility_cost: 15
required_capabilities: [trade]
required_reservations: [source.stock]
executors: [abstract_trade, embodied_trade]
interruptibility: before_commit
retry_policy: bounded_backoff
```

Predicted effects are planning statements. They do not modify authoritative state. The executor must return actual effects through committed outcomes.

Separate epistemic preconditions (what the agent believes) from authoritative execution guards (what the owner validates). An agent can plan an action that fails when it encounters an unexpected condition.

### 10.2 Planner interface

The planner receives an immutable belief snapshot, goal specification, action definitions, resource constraints, and a search budget. It returns a plan, a partial plan, or a failure code. Include the input revision and dependency facts in the result.

Implement goal-oriented action planning as the reference planner. Use a finite symbolic state and parameter grounding from bounded candidate sets. Use A* or uniform-cost search. Use nonnegative transition costs. Use an admissible heuristic when optimality is required. Use a zero heuristic as the reference admissible heuristic.

Support a bounded search with limits for node expansions, plan length, candidates per action, and memory. Return BUDGET_EXHAUSTED when the search reaches a limit. Do not report that a goal is impossible unless the search proves that result in its defined state space.

For numeric state, define finite discretization or a domain-specific planner. For large domains, support hierarchical task decomposition. A planner extension must use the same intent contract.

### 10.3 Plan maintenance

Track the facts on which each remaining action depends. On a relevant fact change, mark the plan for validation. Reuse the valid suffix when possible. Replan after an invalid action, a changed goal, or a failed outcome that invalidates remaining actions.

Permit concurrent actions only when their resource claims and effects do not conflict. Use an action dependency graph for concurrent plans. Detect cycles before dispatch.

## 11. Action execution protocol

### 11.1 Intent envelope

```json
{
  "intent_id": "intent.773",
  "agent_id": "agent.1001",
  "action_type": "acquire_food",
  "parameters": {"source": {"provider": "world", "id": "market.2"}},
  "requested_tick": 4210,
  "deadline_tick": 4300,
  "expected_revisions": {"world.inventory": "r932"},
  "idempotency_key": "instance.1/intent.773",
  "execution_epoch": 4
}
```

### 11.2 State machine

```mermaid
stateDiagram-v2
    [*] --> Proposed
    Proposed --> Validating
    Validating --> Reserved
    Validating --> Rejected
    Reserved --> Dispatched
    Reserved --> Cancelled
    Dispatched --> Running
    Dispatched --> Reconciling
    Running --> Committed
    Running --> Failed
    Running --> Cancelling
    Running --> Reconciling
    Cancelling --> Cancelled
    Cancelling --> Committed
    Reconciling --> Running
    Reconciling --> Committed
    Reconciling --> Failed
    Reconciling --> Cancelled
```

A terminal outcome must include the intent identifier, status, completion tick, actual effects or committed event references, consumed resources, and reason code. Commit each terminal outcome once. A duplicate terminal message must not apply an effect twice.

If a timeout occurs after dispatch, enter RECONCILING. Query the executor or provider for the operation status before retrying. Retry with the same idempotency key when the provider supports idempotent commands. Do not issue a replacement non-idempotent operation while the first operation has an unknown result.

### 11.3 Reservations

A reservation request identifies a resource, amount, owner, priority, expiration, and intent. Acquire multiple reservations in stable resource order or as an atomic bundle. Release all uncommitted reservations when acquisition fails. Use expiry and renewal to recover abandoned reservations. The resource owner must validate the reservation at commit time.

## 12. Simulation fidelity

### 12.1 Fidelity profiles

| Profile | Decision representation | Execution representation |
|---|---|---|
| Embodied | Individual | Detailed host or world interaction |
| Individual | Individual | Simplified movement and interactions |
| Event-based | Individual, scheduled | Discrete outcomes and travel events |
| Aggregate | Cohort or group | Population and resource flows |

A profile defines decision frequency, observation detail, action executor selection, state retention, and transition rules. Profiles are domain data. Do not require a spatial distance calculation.

Select fidelity from observation demand, task significance, external provider constraints, resource budget, and host requests. Add hysteresis and minimum residence time. Allow an explicit fidelity pin for important agents or active operations.

### 12.2 Transition procedure

1. Identify the target profile and affected state scopes.
2. Request an execution safe point.
3. Capture a checkpoint with position or route progress, time, reservations, and incomplete effects.
4. Reconcile committed effects through the checkpoint revision.
5. Revoke the previous execution lease.
6. Convert the checkpoint to the target representation.
7. Grant a new lease with an increased execution epoch.
8. Resume execution from the checkpoint.
9. Publish the transition event.

Reject stale executor commands with an old epoch. If conversion fails, preserve the checkpoint and restore the previous profile with a new lease or suspend the operation. Do not silently create a second agent.

When aggregation removes individual detail, preserve identities and committed obligations in a ledger. Define how to allocate aggregate outcomes to individuals. Conserve declared quantities during expansion and contraction. Use a seeded allocation rule for reproducible reconstruction.

## 13. Time, scheduling, and determinism

Support kernel-driven time and externally driven time. Select one clock authority per instance. The authority can pause or advance the logical clock. The kernel must not advance external time independently.

Implement a priority queue of due events. Events include decision evaluation, threshold crossing, action completion, reservation expiry, observation delivery, and provider synchronization. Use cancellation tokens to invalidate obsolete scheduled events.

Expose separate budgets for decision work, event processing, provider calls, and planning expansions. Carry deferred work forward. Record backlog and oldest-event age. Apply aging or a fair queue to prevent starvation. In strict real-time mode, report overload instead of silently dropping required events.

Use independent seeded random streams derived from instance seed, subsystem identifier, entity identifier, and operation sequence. Persist stream state or counters. For deterministic replay, record external observations and outcomes, configuration versions, and scheduling inputs. Replay without external side effects. External provider behavior is reproduced from the recorded transcript.

## 14. Optional domain modules

The kernel must not require any specific domain module. A domain module can provide schemas, goal generators, action definitions, rules, or a world provider. If an external simulation owns a domain, disable the local authoritative implementation and consume its facts and outcomes.

| Module | Inputs | Outputs |
|---|---|---|
| Needs | Elapsed time, agent events | Need updates, candidate goals |
| Economy | Stocks, offers, demand | Trade intents, price or stock updates if authoritative |
| Factions | Membership, goals, resources | Assignments, group commitments |
| Ecology | Population, habitat, resources | Migration and population events |
| Relationships | Observed interactions | Trust, affinity, obligations |
| Communication | Messages, delivery conditions | Delivered observations |
| Conflict | Participants, context, rules | Action outcomes and consequences |
| Settlement | Capacity, jobs, resources | Affordances and task assignments |

### 14.1 Reference resource and trade module

Represent a resource balance as a nonnegative quantity with a unit and an owner. Represent sources and sinks explicitly. Transfer a quantity by debiting one owner and crediting another in one transaction. Reject insufficient balance. A trade exchanges two or more resources under a transaction contract. Reserve stock and payment before commit. Record each transfer in a ledger.

### 14.2 Reference faction and task module

A group has members, objectives, available resources, and an assignment policy. A task has prerequisites, location or target, required capabilities, capacity, reward, deadline, and status. Select candidates from available members. Score each candidate by eligibility, suitability, travel cost, and existing obligations. Allocate tasks with a deterministic matching rule. Use leases to release abandoned assignments. Permit agents to reject assignments according to domain rules.

### 14.3 Reference semantic location module

A location exposes affordances, capacity, access rules, hazards, and optional connections. A location does not prescribe all agent behavior. An agent discovers available affordances through its observations or authorized queries. Reserve limited-capacity opportunities before execution. Publish changes when availability changes.

### 14.4 Reference interaction resolver

An abstract executor must validate the participants and context, determine an outcome from domain rules and a seeded random stream, and submit the effects to the appropriate authority. It must use the same action outcome schema as an embodied executor. Calibrate abstract outcome distributions against embodied outcomes for equivalent conditions. Store calibration data as versioned domain configuration.

## 15. Host adapter

The host adapter translates between kernel identifiers and host objects. It does not own the kernel's decision state. A host can implement the world provider, but the kernel must not require this arrangement.

Implement the following adapter operations when the applicable capabilities are enabled:

| Operation | Function |
|---|---|
| Attach | Associate a persistent entity with a host representation. |
| Detach | Remove the host representation without removing the persistent entity. |
| Observe | Deliver host observations to the kernel. |
| Execute | Start an embodied action for a valid execution lease. |
| Interrupt | Request an execution safe point or cancellation. |
| Checkpoint | Return resumable action state. |
| Publish interest | Identify entities or areas that require additional fidelity. |

Run host-specific calls on the thread required by the host. Use bounded queues between the kernel and host thread. Do not block the host rendering thread on a remote provider request. Report queue saturation to the coordinator. Do not discard committed outcomes.

An adapter must not create an independent copy of authoritative health, inventory, or position and modify it without an ownership contract. Use host interpolation only for presentation when the host does not own the transform.

## 16. Public API and interoperability

Use a portable compiled kernel. Use Rust or C++ for the reference implementation. Expose a versioned C ABI. Keep protocol schemas independent of the implementation language. Use opaque instance handles. Return explicit status codes. Do not allow language exceptions or panics to cross the ABI.

The following header defines the initial ABI surface. Each buffer contains a versioned message defined by the protocol schema. Functions that return buffers allocate them through the library allocator. The caller must release them with `al_buffer_free`.

```c
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct al_instance al_instance;
typedef struct { const uint8_t *data; size_t len; } al_view;
typedef struct { uint8_t *data; size_t len; } al_buffer;
typedef int32_t al_status;

uint32_t al_abi_version(void);
al_status al_create(al_view config, al_instance **out);
al_status al_register_provider(al_instance *i, al_view descriptor);
al_status al_register_executor(al_instance *i, al_view descriptor);
al_status al_start(al_instance *i);
al_status al_step(al_instance *i, int64_t target_tick, uint32_t work_budget);
al_status al_receive(al_instance *i, al_view message);
al_status al_poll(al_instance *i, al_buffer *out);
al_status al_query(al_instance *i, al_view query, al_buffer *out);
al_status al_snapshot(al_instance *i, al_buffer *out);
al_status al_restore(al_instance *i, al_view snapshot);
al_status al_pause(al_instance *i);
al_status al_drain(al_instance *i);
void al_destroy(al_instance *i);
void al_buffer_free(al_buffer buffer);

#ifdef __cplusplus
}
#endif
```

Use a message-driven integration contract. `al_poll` returns outbound provider queries, commands, executor intents, and notifications. `al_receive` accepts corresponding responses and inbound events. The host or transport implementation routes these messages. Use request identifiers to correlate replies. `al_step` processes bounded work and returns without waiting for remote responses. A subsequent step processes received results. Serialize mutating calls per instance. Allow independent instances to run concurrently.

Define the following status codes in the public header: OK, EMPTY, PENDING, INVALID_ARGUMENT, INVALID_STATE, UNSUPPORTED, CONFLICT, NOT_FOUND, BUDGET_EXHAUSTED, BACKPRESSURE, and INTERNAL_ERROR. Include machine-readable error details in the outbound message queue.

Use JSON for the first inspectable wire implementation. Add a binary codec behind the same logical schema when profiling identifies serialization cost as a constraint. Each message must contain protocol version, instance identifier, message type, correlation identifier, sequence, and payload. Negotiate protocol versions before exchanging operational messages. Reject incompatible major versions. Ignore unknown optional fields. Reject unknown required fields.

For remote operation, support reliable authenticated transport, message size limits, reconnect, duplicate suppression, and heartbeat. Transport authentication must identify the provider and its permitted authority scopes. Do not accept authority claims solely from message payloads.

## 17. Persistence and recovery

A kernel snapshot must contain the configuration hash, schema versions, logical tick, agent records, beliefs, goals, plans, scheduled events, random stream state, authority map, provider cursors, execution epochs, reservations, and outstanding operation identifiers.

Do not require an external world provider to serialize its complete state into the kernel snapshot. Record a provider checkpoint identifier or sufficient revision and cursor data to reconcile with the provider during restore.

Write snapshots atomically. Write a new snapshot to a temporary location, verify its checksum, and replace the active snapshot only after the write succeeds. Retain a previous valid snapshot.

Use a durable operation journal for dispatched commands and received terminal outcomes. Record the command identifier and idempotency key before dispatch. Record a terminal outcome before applying its projection. During restore, reconcile outstanding operations with their authoritative owners. Do not replay external mutations from a local journal without idempotency or explicit reconciliation.

Support schema migration functions. Apply migrations in version order. Test migrations against archived snapshots. Reject incompatible state without changing the source snapshot.

## 18. Failure handling and operational limits

| Condition | Required response |
|---|---|
| Provider unavailable | Suspend affected operations; retain independent work. |
| Stale observation | Apply freshness rules; request new information if required. |
| Revision conflict | Refresh facts and revalidate. |
| Executor timeout | Reconcile operation status before retry. |
| Reservation expired | Stop conflicting execution and reacquire or replan. |
| Planner budget exhausted | Defer or use a declared fallback goal. |
| Invalid incoming schema | Reject the message; record the error. |
| Scheduler overload | Apply backpressure and report backlog. |
| Provider event gap | Resynchronize the affected scope. |
| Lease loss | Stop execution; reconcile at the authority. |

Set finite limits for agents, facts, queue entries, outstanding requests, memory per agent, planning nodes, and message sizes. Expose limits in configuration. Reject new work when a hard limit is reached. Do not remove persistent records to make room unless an explicit retention rule permits removal.

Sandbox executable domain extensions. Give each extension access only to its declared capabilities. Restrict execution time, memory, and external I/O. Prefer declarative expressions for ordinary conditions and effects.

## 19. Observability and authoring tools

Implement structured events for goal selection, utility contributions, plan generation, plan rejection, action dispatch, outcome, belief update, reservation, fidelity transition, and provider synchronization.

Each event must contain logical time, instance identifier, affected entity, event type, and correlation identifiers. Include the relevant revision and reason code. Use bounded retention and configurable sampling for diagnostic events. Do not sample durable command and outcome records.

Provide a headless inspector with the following functions:

- Advance, pause, and step logical time.
- Inspect agents, groups, beliefs, goals, and plans.
- Display provider facts separately from agent beliefs.
- Inspect action dependencies and reservations.
- Display event queues, provider health, and execution leases.
- Filter and export causal event traces.
- Compare two runs with the same initial state and input transcript.
- Inject authorized test events through the normal provider contract.

Expose metrics for active agents by fidelity, decision latency, planner expansions, event throughput, backlog, provider latency, conflict rate, memory use, and unresolved operations. Measure wall-clock runtime separately from logical time.

## 20. Reference configuration

```yaml
schema_version: 1
instance:
  id: demo
  seed: 7321
  tick_duration_ms: 1000
  clock_authority: kernel
  synchronization: strict
providers:
  - id: world
    type: reference_graph_world
    capabilities: [snapshot, query, subscribe, submit, status, topology]
executors:
  - id: abstract
    type: reference_event_executor
    fidelity: [individual, event_based]
limits:
  agents: 1000
  planning_expansions_per_decision: 2000
  plan_length: 32
  outstanding_requests: 4096
  max_events_per_step: 10000
fidelity:
  individual:
    decision_interval_ticks: 5
  event_based:
    decision_interval_ticks: 60
  minimum_residence_ticks: 30
modules: [needs, relationships, tasks, trade]
```

The values specify the reference test configuration. Expose each value as an adjustable parameter. The production deployment must select limits from workload measurements.

## 21. Reference scenario

Create a world with a settlement, a market, a forest, a mine, and an outpost. Connect these locations through routes with travel durations. Create 100 agents and three groups. Assign different capabilities, stocks, needs, and relationships. Expose food acquisition, travel, rest, trade, work, and communication as actions.

Run the following scenario:

1. Reduce the food stock at the settlement.
2. Advance the clock until agents select food-related goals.
3. Permit agents to discover alternative food sources through observations.
4. Reserve a limited stock at the market.
5. Dispatch travel and trade actions.
6. Close one route while an agent travels.
7. Deliver route information only to agents with a valid information source.
8. Verify that informed agents replan and uninformed agents retain their previous beliefs.
9. Increase the fidelity of one travelling agent.
10. Transfer execution at its current route progress.
11. Complete its action through the replacement executor.
12. Reduce its fidelity and continue the simulation.
13. Save and restore the instance with a trade outstanding.
14. Verify that each committed transfer occurs once.

Repeat the scenario with the reference world provider in a separate process. Repeat it with a host adapter that renders agents but does not own world state. Use the same kernel and domain definitions in all three deployments.

## 22. Verification requirements

| ID | Test | Acceptance condition |
|---|---|---|
| V-001 | Headless operation | Kernel runs without host or rendering dependencies. |
| V-002 | External provider | Kernel operates with the reference provider disabled and a remote substitute enabled. |
| V-003 | Read-only provider | Observation mode emits proposals and no mutations. |
| V-004 | Authority conflict | Configuration with overlapping mutable ownership is rejected. |
| V-005 | Information separation | A hidden world change does not affect an uninformed agent's plan before an observation or permitted inference. |
| V-006 | Planning | A finite reference domain produces a valid minimum-cost plan with an admissible heuristic and sufficient budget. |
| V-007 | Bounded planning | Search stops at its configured expansion limit and reports budget exhaustion. |
| V-008 | Resource contention | Concurrent requests cannot consume more than the available resource. |
| V-009 | Duplicate delivery | Repeated outcome delivery changes state only once. |
| V-010 | Timeout after commit | Reconciliation recovers the committed result without duplicate mutation. |
| V-011 | Fidelity transfer | Identity, committed state, obligations, and action progress survive the transition. |
| V-012 | Stale lease | A command from a revoked execution epoch is rejected by its authority. |
| V-013 | Aggregate conservation | Expansion and contraction preserve declared conserved quantities. |
| V-014 | Replay | Identical initial state and recorded input transcript produce identical canonical state hashes. |
| V-015 | Persistence | Save and restore preserve scheduler, beliefs, plans, and outstanding operations. |
| V-016 | Event gap | A missing provider event triggers resynchronization. |
| V-017 | Provider isolation | A failed provider does not stop work that has no dependency on it. |
| V-018 | Clock authority | The kernel does not advance beyond an externally authorized tick or strict watermark. |
| V-019 | Host portability | Two host adapters execute the same domain definitions without changes to the kernel. |
| V-020 | ABI | A foreign-language client creates, steps, queries, and destroys an instance without invalid memory access. |
| V-021 | Overload | Bounded queues and backpressure preserve mandatory outcomes under load. |
| V-022 | Cross-authority trade | A failed commit follows the declared compensation or coordinated transaction procedure. |

Add unit tests for each rule and state transition. Add property tests for conservation, idempotency, and scheduler ordering. Add fault-injection tests for dropped, delayed, reordered, and duplicate messages. Add integration tests for each provider and executor. Use fixed seeds for regression cases and varied seeds for behavioral exploration.

## 23. Implementation sequence

### Phase 1 — Protocol and headless kernel

Implement schemas, instance lifecycle, authority registration, logical clock, event queue, entity store, provider interface, and reference graph provider. Implement the message envelope and snapshot format. Complete V-001, V-002, V-004, V-016, and V-018.

### Phase 2 — Agent decision system

Implement observations, beliefs, needs, utility scoring, GOAP, plan invalidation, and the abstract executor. Implement reference resource and task rules. Complete V-005, V-006, V-007, and V-008.

### Phase 3 — Reliable execution

Implement reservations, execution leases, operation journal, idempotent outcomes, cancellation, and reconciliation. Complete V-009, V-010, V-012, V-015, and V-022.

### Phase 4 — Variable fidelity

Implement profile selection, checkpoint conversion, embodiment, and aggregate ledgers. Complete V-011 and V-013.

### Phase 5 — Portability and tooling

Implement the public C ABI, remote transport, inspector, replay, and two independent host adapters. Complete V-003, V-014, V-017, V-019, V-020, and V-021.

### Phase 6 — Performance and domain expansion

Measure the reference scenarios at 100, 1000, and 10000 agents. Record hardware, configuration, provider latency, workload, memory, and logical-time throughput. Compare full individual evaluation with event scheduling and aggregate profiles. Optimize the measured bottlenecks. Add optional domain modules without adding dependencies from the kernel to those modules.

## 24. Definition of completion

The implementation is complete when all required acceptance tests pass, the public interfaces have versioned schemas and integration examples, and the reference scenario operates with an internal world provider, an external world provider, and at least two independent host adapters.

The same agent decision definitions must operate across these deployments. Each deployment must preserve authority boundaries, persistent identity, causal ordering, and committed consequences.
