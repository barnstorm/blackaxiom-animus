# BLACKAXIOM / ANIMUS

## Addendum 01 — Persistent agency, collective behavior, and decision provider integration

**Document type:** Engineering specification addendum  
**Revision:** 1.0  
**Applies to:** A-Life Middleware Engine, version 0.1  
**Status:** Proposed implementation requirements

## A1. Purpose and applicability

Extend the A-Life kernel to support persistent activities, collective agents, behavioral adaptation, replaceable decision stages, and verifiable emergent behavior. Preserve independent operation with an internal or external world provider.

Read this document with the base specification. All base requirements remain applicable. The requirements in this addendum take precedence where this document explicitly extends or replaces a base requirement. Use `must` for a mandatory requirement, `should` for a recommended implementation, and `may` for an optional capability. Use one defined term for each concept. Keep requirement identifiers stable.

### A1.1 Related specifications

| BlackAxiom component | Source contract | Use in this addendum |
|---|---|---|
| ANIMUS | A-Life Middleware Engine v0.1 | Base requirements |
| ORACLE | Decision Provider SDK, §§6–15, 19–21 | Decision stages, jobs, model access, and results |
| NEXUS | Simulation Integration SDK, §§7–14, 18–19 | Authority, provider adapters, synchronization, persistence |
| EDICT | Persistent World Simulation Engine v1.0 and Addendum 01 | Optional world provider |
| OMEN | Conditional Narrative Graph Engine v1.0 | Optional narrative requests and observation |

The names in the first column identify projects. They do not establish mandatory library dependencies.

### A1.2 Change map

| Base section | Extension |
|---|---|
| §§4–5 | Add scoped controller ownership and staged decision work. |
| §§7–9 | Add activity records, persistent routines, and adaptation. |
| §§10–11 | Extend the planner interface to all decision stages. Preserve intent execution. |
| §§12–13 | Add decision continuity, fidelity calibration, and bounded wake-up policies. |
| §14 | Extend the reference faction module to collective agency. Add autonomous interaction fixtures. |
| §§16–19 | Add decision messages, persistence fields, and diagnostic records. |
| §§20–24 | Add reference scenarios, acceptance tests, and implementation gates. |

## A2. System boundary and independence

- AN-A001: The kernel must run without EDICT, ORACLE's runtime, NEXUS's coordinator, OMEN, SCRIBE, or a game engine.
- AN-A002: The kernel must accept a game-native decision provider, a compiled provider, or an external decision service through the same semantic contract.
- AN-A003: A deployment must be able to combine providers with different implementation types.
- AN-A004: The kernel must not require a coordinate system, character body, combat model, institution, or economic model.
- AN-A005: Domain rules must remain under the configured world authority. The kernel must not duplicate those rules as authoritative effects.
- AN-A006: The reference headless configuration must demonstrate persistent autonomous activity without a player, host representation, or external decision service.

ARC-009 of the base specification prevents mandatory decision rules from being available only through a host adapter. It does not prohibit an optional game-native decision provider. The host adapter must not be a mandatory dependency of the kernel.

## A3. Terms and record ownership

| Term | Definition |
|---|---|
| Activity | An identified course of behavior with progress, participation conditions, and a lifecycle. |
| Routine | A definition that permits repeated activity at specified times or conditions. |
| Commitment | An accepted obligation with a defined responsible subject and disposition rules. |
| Collective agent | A decision subject that can coordinate other subjects through authorized assignments. |
| Controller | A component or participant with decision authority for a subject and scope. |
| Decision scope | A declared set of decision rights for a subject. |
| Decision epoch | A fencing value for a decision scope. |
| Adaptation | A permitted change to a persistent preference, estimate, or policy state. |
| Calibration | Comparison of results from declared fidelity profiles under equivalent test conditions. |

Use the base ownership map as the default. Extend the map as follows.

| State | Default authority | Alternative authority |
|---|---|---|
| Activity execution state and plan | ANIMUS | Registered activity or decision provider |
| Persistent world obligations, membership, resources | World provider | Configured domain authority |
| Private preferences and policy state | ANIMUS or registered decision provider | Registered cognition provider |
| Beliefs and goals | ANIMUS in standalone mode | EDICT or another registered authority |
| Group assignment record | Configured group authority | External institution provider |
| Decision epoch and controller assignment | Registered control authority | Host or integration coordinator |

Register one writer for each mutable field family. A goal or belief owned by EDICT must remain a projection in ANIMUS. Submit proposed changes through the EDICT authority. A controller may select an action without owning the world state affected by that action. A collective agent must not obtain write access to member records through membership alone.

## A4. Persistent activities and routines

### A4.1 Activity definition

Each activity definition must specify:

- Qualified definition ID and version.
- Permitted subject types and required capabilities.
- Eligibility, start, continuation, suspension, resumption, completion, and failure conditions.
- Required roles, participant cardinalities, and assignment rules.
- Progress schema, progress units, and update authority.
- Required resources, reservations, and conflict scopes.
- Applicable goal, routine, or commitment references.
- Interruption boundaries and cancellation effects.
- Deadline, retry, and abandonment policies.
- Permitted decision and execution profiles.

An activity must not directly commit a world effect. Use the intent and outcome protocol in base §11. Progress must distinguish estimated progress, confirmed progress, and committed effects.

### A4.2 Activity instance

```json
{
  "activity_id": "activity.15",
  "definition_id": "demo:work_shift",
  "subject_id": "agent.1001",
  "goal_refs": ["goal.9"],
  "commitment_refs": ["commitment.3"],
  "participants": [{"role": "worker", "agent_id": "agent.1001"}],
  "status": "active",
  "created_tick": 100,
  "progress": {"confirmed_units": 2, "required_units": 8},
  "active_plan_id": "plan.8",
  "active_intent_ids": ["intent.773"],
  "reservation_refs": [],
  "next_wake_tick": 105,
  "revision": 4
}
```

Use a stable activity ID. A new plan must not create a new activity unless the activity policy requires replacement. Persist the activity across host unload, save, decision-provider replacement, and fidelity change.

### A4.3 Lifecycle

| State | Permitted next states |
|---|---|
| `proposed` | `active`, `rejected`, `cancelled` |
| `active` | `suspending`, `completed`, `failed`, `abandoning` |
| `suspending` | `suspended`, `completed`, `failed` |
| `suspended` | `active`, `abandoning`, `failed` |
| `abandoning` | `abandoned`, `completed`, `failed` |
| Terminal state | None |

Use a pending state while an action outcome is unknown. A suspension or abandonment must not imply that outstanding effects did not occur. Reconcile outstanding intents before final disposition. Release reservations only when the resource authority permits release. Retain terminal history.

### A4.4 Routines

A routine must define a recurrence condition, activity template, permitted start window, missed-occurrence policy, maximum overlap, and next evaluation time. Derive a stable occurrence key from the routine ID and recurrence index. Restore the next occurrence after save. Do not create an occurrence twice.

Support event-driven routines and time-based routines. Do not require a calendar or a day-night cycle. A routine may define a repeating work assignment, a patrol, a periodic resource request, or a recurring abstract operation.

### A4.5 Concurrent behavior

An agent may hold multiple goals and activities. The existing `current_goal` field must remain a projection of the selected primary goal in the default profile. Maintain additional goal references in a versioned component. Declare capacity and exclusivity scopes for each activity. Distinguish a goal that remains valid from an activity that can execute now.

When urgent work interrupts an activity:

1. Check the interruption policy and the active action's safe boundary.
2. Request suspension or cancellation through the execution coordinator.
3. Reconcile completed effects.
4. Record progress, commitments, and the resumption condition.
5. Start conflicting work only after the authority permits it.
6. Revalidate the suspended activity before resumption.

Do not restart completed work merely because a plan changes. Do not maintain an unbounded number of suspended activities. Apply the configured disposition policy at the limit.

## A5. Collective agency

Extend base §14.2. A group may remain a passive membership record. It may also register as a collective agent. A collective agent must use the same lifecycle, observation, decision, intent, and outcome interfaces as an individual agent.

### A5.1 Collective state

Maintain subject ID, member references, membership revision, governance or assignment policy, collective goals, shared observations, decision profile, capability references, delegated authority, and assignment ledger. Do not duplicate member inventories in the collective record. Read aggregate quantities from the authoritative resource owner.

Support nested collectives and overlapping memberships. Reject cycles in an active delegation chain. A membership graph need not be a tree. Apply finite depth and fan-out limits to recursive delegation. Do not infer that membership grants access to private beliefs.

### A5.2 Assignments

An assignment must identify the issuer, recipient, activity or goal, scope, priority class, required resources, acceptance condition, deadline, revocation condition, and cause. Track `proposed`, `accepted`, `declined`, `active`, `suspended`, `fulfilled`, `failed`, `revoked`, and `expired` as assignment states. Define permitted transitions in the schema. Use an operation receipt for the acceptance and terminal disposition.

A collective may propose assignments. The registered group or world authority must validate the issuer's rights. The recipient must accept or decline according to the applicable policy. A compulsory assignment requires explicit domain authority. The kernel must not bypass a recipient's execution constraints.

### A5.3 Coordination

Permit shared plans with subject-specific tasks and dependency conditions. Store one plan definition with separate progress records where applicable. Resolve resource claims through the resource owner. Use a stable allocation procedure when several agents request the same task. Allow a custom ORACLE assignment provider. Validate its output before the authority commits it.

Propagate outcomes upward only through permitted reports or committed aggregate projections. Propagate objectives downward through assignments, not direct mutation of the subordinate agent's decision state.

## A6. Decision provider contract

Extend base §10.2. Retain utility goal selection and finite GOAP as required reference mechanisms. They are not mandatory mechanisms for every agent. Implement the ORACLE semantic contracts without requiring the optional ORACLE scheduler or algorithm packages.

### A6.1 Provider registration

Register a provider descriptor with implementation ID, version, supported stage types, context and result schemas, execution mode, capabilities, work units, persistence schema, deterministic replay mode, and trust boundary. Reject an incompatible required stage. Resolve each archetype to a profile; permit per-agent, per-group, and per-fidelity overrides. Reject ambiguous overrides.

Support direct host callbacks, built-in modules, statically linked providers, dynamic libraries, and message-based external providers. Script or WASM adapters may be added. Use the ORACLE native callback and message contracts. For ANIMUS message-based integration, carry decision messages through `al_poll` and `al_receive` as specified in ORACLE §21. Use the existing C ABI for instance ownership and buffer management.

### A6.2 Decision stages

| Stage | Output |
|---|---|
| Observation processing | Authorized normalized observations |
| Inference | Proposed belief updates with provenance |
| Motivation | Ranked motivations |
| Goal selection | Goal proposal |
| Candidate generation | Typed candidate set |
| Planning | Plan proposal |
| Evaluation | Scored or ordered alternatives |
| Action selection | Action proposal |
| Assignment | Assignment proposal |
| Arbitration | Selected nonconflicting proposal set |
| Adaptation | Proposed policy or memory update |

A complete end-to-end provider may replace the default stages. A stage that selects a behavior tree action must use the action proposal contract. A behavior tree that executes an action must register as an executor separately.

### A6.3 Job processing

Create an immutable decision context with job ID, subject, scope, decision epoch, profile version, logical tick, frontier, observer token, current goals, activities, commitments, action signatures, model capabilities, and work limits. Include only authorized information. Pin reads to the context frontier.

Use ORACLE job states and result kinds. A decision result must identify its source job, input frontier, dependencies, validity limit, and work used. A pending job must not block the simulation thread. Advance resumable jobs within the configured work budget. A partial plan may execute only when the declared policy permits a validated executable prefix.

Before a result enters arbitration, validate its schema, job ID, epoch, scope, deadline, and dependency revisions. Reject incompatible or stale results. Refresh only the required inputs when a valid result permits revalidation. Do not report `budget_exhausted` as proof of impossibility.

### A6.4 Arbitration and dispatch

Use a configured arbitration policy for conflicting recommendations. Compare numeric scores only when they share a declared scale or conversion rule. Give applicable hard constraints and interruption rules precedence over scores. Use stable tie-breaks. Assign a stable intent ID to each accepted executable proposal. Preserve source job and result IDs in its causal record. Dispatch through base §11 only. A selected proposal is not a committed outcome.

A rejected result may cause a new job, fallback, or wait. Bound retries and fallback depth. A failed external provider must not prevent independent agents from acting.

### A6.5 Controller transfer

At a permitted barrier, stop new jobs for the scope, cancel or reconcile outstanding jobs, preserve accepted commitments, increment the decision epoch, transfer declared provider state, register the new controller, and resume. Reject a late result with an obsolete epoch. This does not revoke an execution lease unless execution authority also changes. Reconcile action execution separately under base §11 and §12.

Human, game-native, and external controllers must be interchangeable under this procedure. Preserve agent identity and activity progress. If migration is unavailable, use the declared cold-start policy or suspend the scope. Never activate two controllers for the same exclusive scope.

## A7. Hypothetical models and information

Use ORACLE §15 for optional model access. A model provider may implement a compact board, symbolic domain, graph, or an isolated world branch. No agent requires a hypothetical model unless its selected algorithm declares that capability.

Construct a model root from the authorized decision context. A belief-sampling model must sample possible hidden states from permitted evidence. It must not expose actual concealed state. Use private random streams. Hypothetical operations must not change live journals, resources, beliefs, or clocks. Validate the selected action through the live authority again.

If a model cannot reproduce a domain operation, return an explicit unsupported or incomplete result. Do not simulate a successful external operation without a declared model. Include model version and approximation policy in the decision trace.

## A8. Behavioral adaptation and social continuity

Provide an optional adaptation stage that updates estimates, preferences, relationship assessments, or provider policy state from permitted observations and committed outcomes. The reference adaptation module must operate without learned models.

Each adaptation rule must declare inputs, output fields, owner, update formula, bounds, rate, retention policy, and provenance. Use deterministic bounded arithmetic for the reference module. For example, update an estimated success rate from an observed binary outcome with a configured fixed-point learning factor. Clamp to the declared interval. Do not treat the estimate as an authoritative world fact.

Record an adaptation key from the rule, subject, and source observation or outcome. Apply each key once. Do not update trust from a concealed interaction or from an uncommitted prediction. If the world owns a relationship, submit a permitted relationship update instead of mutating a local copy.

Permit persistent skills, habits, and dispositions through registered schemas. A skill change that affects authoritative action eligibility requires the world owner's approval. The reference module must distinguish policy preference from capability. Do not require agents to learn or change personality in every domain.

## A9. Scheduling and population behavior

Extend base §13 with indexed subscriptions for activities, goals, observations, assignments, provider jobs, and threshold crossings. Register dependencies when a plan or job starts. Remove obsolete subscriptions at cancellation. Coalesce equivalent wake-up requests while preserving required observations and outcomes.

Use maximum decision intervals for subjects with required autonomous work. Use a fair scheduler and configured priority classes. Report starvation risk, oldest due work, and missed decision windows. A sleeping subject must not cease to exist. A lack of presentation demand must not suspend mandatory world activity.

Define per-profile budgets for decision work, provider queries, adaptation, and activity evaluation. Limit group assignment fan-out and candidate enumeration. Permit batch queries and shared immutable contexts when information scopes match. Do not share private beliefs across subjects for efficiency.

### A9.1 Reference emergent interaction pack

Extend the base reference world with finite resource stocks, production, consumption, transportation, work capacity, exchange, and message delivery. Define resource sources and sinks. Expose all opportunities through permitted observations or queries. Supply individual preferences and group assignment policies. Do not prescribe a scenario-specific response sequence to shortages.

Agents must independently seek resources, consider work, communicate, and revise activities through configured decision mechanisms. The world provider must resolve contention. Different permitted responses may occur. A reference test must distinguish valid variation from violations of rules, accounting, or information boundaries.

## A10. Fidelity continuity and calibration

Extend base §12 and §14.4. A fidelity profile must declare both its decision and execution representations. A change in decision algorithm does not require a change in execution fidelity. A change in execution fidelity does not require a change in controller.

Before transfer, preserve identity, activity and assignment references, private beliefs or their authorized projection, goal and plan dependencies, outstanding operations, and decision continuations. Pin a subject to an applicable fidelity when its current action has no valid conversion. Do not force aggregation of an unconvertible action. An aggregate ledger must preserve individual obligations and conserved quantities. If individual detail cannot be reconstructed exactly, declare the reconstruction policy and retained information.

For each action class that permits both abstract and embodied execution, define a calibration fixture. Specify equivalent initial conditions, controlled inputs, seed list or sample policy, measured quantities, sample size, statistical or deterministic comparison method, and acceptable differences before running the test. Measure duration, resource use, terminal outcome frequencies, and applicable causal effects. Require exact agreement for conserved quantities and mandatory obligations. Use domain-defined tolerance for stochastic distributions. Do not require identical random trajectories across different models.

Publish calibration results with executor and content versions. Reject an unsupported transition or use a compatible fallback if an applicable calibration fails. Do not silently change simulation rules to favor a selected fidelity.

## A11. Integration with EDICT and NEXUS

Use the authority and receipt mappings in NEXUS §§7–12. Support the committed-frontier profile in all integrated deployments. Read the last committed world frontier, evaluate due work, and submit intents for the next permitted boundary. Never advance an external clock independently.

Support the same-tick profile when the world provider advertises phase collection and recoverable decision transactions. For EDICT, collect ANIMUS decisions in phase 6 of EDICT §17. Read the immutable permitted phase view after information delivery. Do not dispatch external effects during collection. Return proposed intents and provisional decision-state changes. Commit or abort provisional state according to the world's durable transaction decision. If the provider cannot support this interface, use the committed-frontier profile.

When EDICT owns a goal or belief, update the local projection from committed records. Disable EDICT's default autonomous decision module only for scopes assigned to ANIMUS. Do not disable independent world agents. Route world-owned external tasks through one executor path. Preserve operation IDs across adapters. A CNG request may establish an opportunity or propose motivation only through registered authority; narrative binding is not decision authority.

## A12. Persistence and diagnostics

Extend the base checkpoint with activities, routines and recurrence cursors, assignment ledgers, collective records, adaptation keys, controller scopes and epochs, provider versions, decision profiles, active jobs, continuations, accepted result ledger, random stream counters, and provisional transaction status. Persist or reconstruct subscriptions from their declared dependencies. Save content and provider hashes.

For a provider that cannot checkpoint internal state, require a declared restart-from-input or recorded-result mode. Reconcile unknown external results before retry. Replay must not call a live external decider unless that replay mode explicitly uses an isolated deterministic instance. Recorded results must match job identity, input context, and provider version. Do not reuse results for different inputs.

Expose activity state, interruption cause, assignment disposition, selected provider and stage, rejected alternatives, budget use, decision epoch, adaptation source, and calibration version. Separate privileged diagnostics from agent-visible information. Inspectors must not mutate agent state or consume simulation randomness.

## A13. Verification requirements

Retain base V-001 through V-022. Add the following tests. Run the same content in standalone and external-provider configurations where applicable.

| ID | Test | Acceptance condition |
|---|---|---|
| AN-V023 | Persistent activity | Replanning and save/restore preserve activity ID and confirmed progress. |
| AN-V024 | Interrupt and resume | An urgent action suspends a conflicting routine; completed effects are not repeated on resumption. |
| AN-V025 | Recurrence | Restore across a recurrence boundary creates each due occurrence once. |
| AN-V026 | Autonomous continuity | Headless reference agents perform recurring activities over 1000 logical ticks without player input. |
| AN-V027 | Disruption | Under a seeded fixture with a reachable alternative supplier, eligible informed agents revise their plan within the configured decision window. |
| AN-V028 | Behavioral diversity | Two reference agents with different declared preferences choose different eligible actions in a fixture with distinct utility rankings. |
| AN-V029 | Resource contention | Independent decisions cannot overdraw a finite stock. |
| AN-V030 | Collective agency | A collective assigns tasks to members, receives outcomes, and revises its shared plan. |
| AN-V031 | Delegation safety | An unauthorized or cyclic delegation is rejected. |
| AN-V032 | Social adaptation | Repeated permitted evidence updates the configured estimate within bounds; duplicate or concealed evidence does not. |
| AN-V033 | Native provider | Host callback replaces reference planning without a kernel change. |
| AN-V034 | External provider | Message-based provider replaces the same stage and produces a valid intent. |
| AN-V035 | Mixed profile | Native reflex, utility goal selection, and external planning coexist with scoped arbitration. |
| AN-V036 | Controller transfer | Old-epoch result is rejected; accepted activity progress survives transfer. |
| AN-V037 | Budget exhaustion | A bounded job returns incomplete status and does not block independent work. |
| AN-V038 | Model isolation | Hypothetical search cannot change live state or expose concealed facts. |
| AN-V039 | Same-tick abort | Failed world tick discards provisional decision state and random draws. |
| AN-V040 | Fidelity calibration | Declared exact invariants and preselected outcome tolerances pass. |
| AN-V041 | Long-duration load | Under declared sustainable input load, due work remains within configured backlog and age limits over 10000 ticks. |
| AN-V042 | Nonspatial operation | An abstract domain runs without position, navigation, or embodiment records. |
| AN-V043 | Recorded replay | External provider results replay with matching state hashes and no live dispatch. |
| AN-V044 | Independent install | Standalone reference tests pass without other BlackAxiom runtimes. |

For performance tests, record hardware, workload, seeds, content hash, work budgets, and limits before execution. Do not infer performance targets from agent count alone. For emergence tests, assert causal invariants and bounded observable responses instead of one mandatory story sequence.

## A14. Implementation sequence

1. Retain the base kernel, world provider, execution, and persistence contracts.
2. Implement persistent activities and routines with the reference planner.
3. Implement ORACLE-compatible provider registration, job lifecycle, typed results, and host callback. Add external transport adapter.
4. Implement collective agents and assignment authority. Implement the reference adaptation module.
5. Extend fidelity checkpoints, scheduler subscriptions, and calibration fixtures.
6. Implement committed-frontier coordination and optional same-tick collection. Test transaction abort and controller transfer.
7. Run behavioral, portability, replay, long-duration, and performance tests. Optimize measured bottlenecks.

## A15. Definition of completion

The base acceptance tests and all applicable tests in this addendum must pass. The standalone reference configuration must sustain autonomous activities without external decision or presentation services. Demonstrate a game-native decider and an external decider with the same action and agent definitions. Demonstrate an external world provider with the internal world disabled. Publish versioned schemas, provider examples, calibration fixtures, and reproducible behavioral traces.

ANIMUS must remain a persistent agency framework. It must not become an authoritative world simulator, a mandatory decision algorithm, or a narrative engine.
