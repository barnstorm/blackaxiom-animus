# BlackAxiom ANIMUS

**What it is for.** ANIMUS provides persistent agency: what an actor believes, needs, wants, plans and is doing. It is independent of how the environment is represented (a graph, a grid, continuous space, or none) and of how actions are carried out (an abstract executor or an embodied one in a host). It is not only character AI: an actor is anything that does things. ANIMUS does not own the truth about the world; it holds beliefs and asks a provider for facts. How the packages divide the work: [BlackAxiom architecture](https://github.com/barnstorm/blackaxiom-nexus/blob/main/ARCHITECTURE.md).

Persistent autonomous agent middleware kernel (beliefs, motivations, GOAP planning, reliable execution, variable fidelity, cross-authority trade coordination, and C ABI `include/animus_sdk.h`).

Depends only on `blackaxiom-nexus`. Never links to ORACLE, EDICT, OMEN or any game engine (`ARC-001`, `ARC-002`; `tests/alone.rs`, AN-V044, fails if any of them enters the tree).

```
cargo test
cargo build --release                        # builds rlib + cdylib (include/animus_sdk.h)
cargo run --release --bin animus -- scenario
cargo run --release --bin animus -- bench 1000
```

## C ABI smoke test

`cargo test --test abi` compiles and runs `tests/c_smoke.c`, a C11 client that uses only `include/animus_sdk.h` and
the shared library, through
`a_client_compiled_against_the_public_header_owns_releases_refuses_and_lives_the_lifecycle` (ownership of the
handle and of every buffer, each status the header names, refusals that leave the instance unchanged, and the
lifecycle); `the_public_header_defines_the_status_codes_the_library_returns` checks every `AL_*` constant of the
header against the library's. To run the client by hand on Windows with GCC on PATH and the default Cargo target
directory, build the shared library with `cargo build --lib`, then compile it as shown below and pass it one argument: the
path of a snapshot whose `body.schema_version` is past what this library reads, with `checksum` set to the SHA-256 of
that body (the test writes such a file; without the argument the client stops with its usage).

```sh
gcc -std=c11 -Wall -Wextra -Werror -Iinclude tests/c_smoke.c target/debug/animus.dll -o target/debug/c_smoke.exe
./target/debug/c_smoke.exe <snapshot-with-an-unsupported-schema-version.json>
```

## Actor retirement

An authenticated host can submit the ANIMUS operation `agent.retire` (schema 1, `parameters.agent_id`,
no `actor_ref` or execution epoch). The provider returns a terminal receipt; an identical operation ID and
payload replays that receipt without another `agent.retired` event. C clients send `{ "type": "agent.retire",
"agent_id": "..." }` through `al_receive` and receive `agent.retired` from `al_poll`. The host must reconcile
open intents and remove the actor from any cohort before retiring it. Retirement stops new decisions and
retains the actor ID across snapshots; it does not deactivate the corresponding world entity.

## Individual decision scheduling

`step(target_tick, work_budget)` bounds both clock advancement and individual decision evaluations across
the call; each has an independent quota of `max(1, work_budget)`. Planning stages keep their own limits.
Under overload the oldest due tick leads, ties rotate by tick in stable actor-ID order, and skipped due actors
keep their existing due tick across restore. `decision.deferred` reports each missed evaluation.
`inspect()` reports spent individual evaluations on the current instance and the pending due-work state.

## Implemented runtime paths

See [Addendum field dispositions](ADDENDUM-FIELD-DISPOSITIONS.md) for A4/A5/A8 evidence and limitations.

- **Core Kernel & Lifecycle (`animus::kernel`, `animus::types`)**: Runtime transitions among `CREATED`, `RUNNING`, `PAUSED` and `DRAINING`, 10-step update cycle, authority map rejecting overlapping ownership (`V-004`), `Observation` read-only mode (`V-003`), external clock & strict watermark enforcement (`V-018`), bounded queue backpressure (`V-021`), provider failure isolation (`V-017`), event-gap resynchronization (`V-016`), read-only `KernelInspector`, and `HostAdapter` portability (`V-019`).
- **Perception, Beliefs & Inference (`animus::beliefs`)**: Strict separation of authoritative world state from agent beliefs (`V-005`), confidence corroboration & conflict reconciliation, expiry/decay, bounded episodic memory, and cycle-safe `InferenceRule` evaluation.
- **Motivation & Planning (`animus::motivation`)**: Linear `NeedRule` updates, utility `GoalDef` selection with hysteresis & minimum commitment and an uninterruptible goal held to its boundary, GOAP planning via the kernel's own reference planner, `animus::reference::GoapSearch` (`V-006`, `V-007`), and dependency-tracked `ActivePlan` invalidation.
- **Reliable Execution & World Provider (`animus::world_provider`, `animus::kernel`)**: `WorldProvider` contract + standalone `ReferenceGraphWorld` with atomic reservations (`V-008`), durable operation journal, idempotent terminal outcomes (`V-009`), timeout reconciliation (`V-010`), and two-phase `TradeCoordinator` with compensation (`V-022`).
- **Variable Fidelity (`animus::fidelity`)**: `FidelityManager` with hysteresis, pins, 9-step safe transitions (`V-011`), monotonic epoch fencing through NEXUS's `Lease` in a `LeaseManager` (`V-012`), and conserved-quantity `AggregateCohort` contraction/expansion (`V-013`).
- **Addendum 01 (`animus::agency`, `animus::modules`)**: Persistent `ActivityInstance` with confirmed progress, urgent interrupt/resume without repeating work, recurring `RoutineDef` with idempotent occurrence keys, and both as content (A4.1, A4.4): the actor package's `activities` section (`ActivityDefinition`: the archetypes permitted to carry it out, the capabilities it requires, the goals it serves, the progress units that complete it, its conflict scope, whether it can be interrupted) and `routines` section (`RoutineSpec`: for every actor of an archetype or one named actor, the activity, its interval, first tick, and the units, overlap and scope it overrides), loaded with the rest, validated against the package's goals, archetypes, actors and activities, the required capabilities checked as shared names, and instantiated as one routine per actor named; with definitions loaded an activity must name one its subject may carry out, and an instance cites its definition's goals, `CollectiveAgent` & `AssignmentRecord` with unauthorized/cyclic delegation rejection, bounded idempotent `AdaptationEngine`, `CalibrationFixture` exact-invariant + tolerance checks, `KernelModuleLoader` with cycle rejection, and same-tick provisional `prepare`/`commit`/`abort`.
- **Persistence, Replay, C ABI & Reference Scenario (`animus::abi`, `animus::scenario`, `include/animus_sdk.h`)**: Checksummed snapshots & restore (`V-015`), deterministic canonical hashing (`V-014`), the `al_*` C ABI (`V-020`), and an in-process reference scenario. Separate-process deployment and an adapter-driven repeat are not demonstrated.

## Beliefs that fade

A package may carry `belief_decay` rules (spec 8, confidence decay). Without any, beliefs keep their confidence
until they expire, as before.

```json
"belief_decay": [
  {"id": "sightings", "predicate": "last_seen_at", "per_tick": 50, "forget_at": 200},
  {"id": "grudges",   "predicate": "wronged_by",   "per_tick": 1, "interval_ticks": 30, "forget_at": 300},
  {"id": "home",      "predicate": "lives_at",     "per_tick": 0},
  {"id": "guards",    "predicate": "*", "archetype": "guard", "per_tick": 5}
]
```

- Each tick an observed belief that was not confirmed that tick loses `per_tick` confidence.
- At or below `forget_at` it is forgotten, and a plan that depended on it is invalidated.
- The most specific rule applies: archetype and predicate, then predicate, then archetype, then `*`.
- `per_tick: 0` exempts a predicate from a wider rule.
- `interval_ticks` (1 unless given) makes it lose `per_tick` once in every so many ticks, counted from when the
  belief was last confirmed. The grudge above lasts 21,000 ticks.
- An actor rests until the next tick that fades or expires a belief of its own, when that is at least four ticks off.
  So slow fading costs little: 10,000 actors with one fading belief each took 16 ms a tick at `interval_ticks: 1` and
  1.6 ms at 30 (release build, beliefs begun on different ticks). Beliefs begun on one tick also fade on one tick:
  10,000 such steps together took 47 ms.
- Inferred beliefs do not fade; they stand on their premises.

A snapshot now also restores each agent's capabilities, memberships, observer policies, preferences, lifecycle (a
retired agent stays retired after a load) and the tick its goal and fidelity were set.

## Learning (`src/learning.rs`, addendum A8)

A package may carry `learning_rules`. A perception rule sets a belief; a learning rule moves one, part of the way toward
the evidence each time. Without any, nothing is learned.

```json
"learning_rules": [
  {"id": "learning:lost", "event_type": "match.finished", "recipients": {"payload": "loser"},
   "subject": {"payload": "winner"}, "predicate": {"value": "wary"}, "value": {"value": true},
   "rate": 250, "min": 0, "max": 1000, "initial": 0, "keep_evidence_ticks": 100},
  {"id": "learning:bell", "event_type": "dog.fed", "subject": {"payload": "near"},
   "predicate": {"value": "means_food"}, "value": {"value": true}, "rate": 300,
   "given": {"{subject}.ringing": true}, "otherwise": 0}
]
```

- The estimate is the actor's own belief (`<winner>.wary`), so goals, targets and conditions read it as they read any
  belief, and it is put to a world that owns beliefs like any other. There is no second store of it.
- `value` is the evidence: a whole number, or true for `max` and false for `min`. Anything else teaches nothing. The step is
  `(evidence - estimate) * rate / 1000` in whole numbers, then held within `min` and `max` (`AdaptationRule::step`).
- `given` makes it associative (Hebbian): the event is evidence only while the actor believes those facts. `{subject}` is what
  the estimate is about. When they do not hold, the estimate moves toward `otherwise`, or stays as it is without one. How
  long a belief lasts (`expires_after`) is how close together two things must happen.
- An actor learns only from events it may see. One event teaches an actor once by one rule; that is remembered
  for `keep_evidence_ticks`, as one record for everyone the event taught, then dropped. Records and estimates are in the
  checkpoint.
- The belief's evidence names the rule, the event, and the step (`from`, `toward`).
- A learned estimate fades by `belief_decay` like any belief. Once forgotten, the next lesson starts from `initial`.
- A relationship the world owns is not learned here: ask the world to change it.

A goal's weight may read a belief about whoever another belief names: `{"belief": "{agent.across}.wary"}` is how wary the actor is
of the one it believes to be `agent.across`. One goal then serves every opponent.

## Level of detail, collectives and work on offer (`src/life.rs`)

Three parts of artificial life the kernel now runs each tick, before agents decide. All three are content in the
agent package and are written only when present. See `blackaxiom-nexus/A_LIFE_REVIEW.md`, gaps G1 to G3.

**Fidelity policy** (spec 12.1). Which profile each agent is held at, and what a profile means:

```json
"fidelity": {
  "default": "event_based", "hysteresis": 100, "min_residence_ticks": 2,
  "profiles": {"embodied": {"max_agents": 4, "executor": "host:scene"},
               "event_based": {"decision_interval": 4, "observes": "addressed"}},
  "rules": [{"id": "watched", "profile": "embodied", "min_demand": 700},
            {"id": "busy", "profile": "individual", "min_significance": 20, "archetypes": ["archetype:guard"]}]
}
```

- A profile's settings: how often its agents decide, whether they hear every event they may perceive (`all`) or only
  those addressed to them, which executor carries out their actions, and how many agents it has room for.
- Rules are tried in order for each agent, the most observed agent first, so a limited profile goes to those who
  need it most. The first rule an agent meets, with room left, decides. Otherwise the default applies.
- Demand is the host's: `set_observation_demand(agent, 0..=1000)`. Significance is the priority class of the
  agent's goal.
- An agent changes profile only at a safe point (no intent under way), and not before `min_residence_ticks`. It
  keeps a profile until its demand falls `hysteresis` below the rule's.
- `request_fidelity(agent, profile, executor)` is a host's request. It outranks the policy until
  `withdraw_fidelity_request(agent)`. Each change of executor is a new execution epoch, and an outcome reported
  under an old one is refused (spec 12.2).
- An agent at the `aggregate` profile decides as its cohort, not for itself (spec 12.1: its decision
  representation is "Cohort or group"): it selects no goal, plans nothing, sends no intent, answers no assignment
  or proposal, and is offered no work (`propose_assignment` refuses it, `PRECONDITION_FAILED`). It goes on
  perceiving, and its needs and obligations stay as they are; it decides at once when it is individual again.
  `decides_individually(agent)` says which.
- A member of a cohort (`contract_cohort`) keeps the aggregate profile while the cohort's ledger holds it: the
  policy passes it over and `request_fidelity` refuses it. `expand_cohort` changes it, or `revert_contraction`
  when the conversion failed. `cohort_of(agent)` names the cohort.
- `revert_contraction(cohort)` undoes a contraction the world refused (spec 12.2: "If conversion fails ... restore
  the previous profile with a new lease"). The ledger keeps each member's profile and executor from before the
  contraction (`previous`). The revert gives them back under a new lease epoch, with one `fidelity.changed` event
  (reason `reverted`), and allocates nothing, because the world never moved the quantities. Unlike an expansion, it
  is done inside the minimum residence and for a pinned member. An unknown cohort, or a ledger whose member is not
  aggregate, is refused with nothing changed.

**Collectives** (A5). A group that hands work to its members:

```json
"collectives": [{"id": "collective:watch", "group": "group:watch", "speaks_for": "agent:captain",
                 "targets": {"believed": "trouble", "equals": true},
                 "score": [{"belief": "size", "weight": 2}, {"belief": "distance", "weight": -1}],
                 "per_target": 1, "max_active": 3, "assigns": "ordered_to", "lease_ticks": 10,
                 "priority_class": 20, "compulsory": false}]
```

- Members are the active agents with the group among their memberships.
- A target is any subject the collective believes has the named predicate. It decides on the beliefs of
  `speaks_for`, or on observations addressed to the collective itself (`def.id`, in its own belief store) when
  `speaks_for` is absent; it never pools its members' private beliefs and never reads the world (A5.1).
- Targets are ranked with the kernel's own reference utility evaluator (`animus::reference`): each believed
  number about the target times its weight.
- An assigned member comes to believe `{target}.<assigns> = true`, and `false` when the assignment ends. The
  member's own goals and actions use that belief, so an order becomes an ordinary intent.
- The member answers for itself. A member whose own best goal has a higher priority class declines, unless the
  assignment is compulsory; a decision point, when one is installed, is put the assignment first
  (`DecisionRequest::Assignment`, the answers `accept` and `decline` with the rule's own first) and what it
  answers stands. Each transition is logged as `assignment.<status>` with the reason.
- Compulsory proposals also require an explicit right: trusted `CollectiveAgent` registration may specify
  `compulsory_scopes` (empty on older snapshots). With a capability-owning world, a committed world grant
  `compulsory:<scope>` (or `compulsory:*`) supplies the right alongside normal delegation; a registered group
  may also authorize it within the scope of its own verified membership. For authored collectives, `compulsory`
  in the registered group definition supplies this group declaration. An assignment deadline at or before the
  kernel tick is refused at proposal (`assignment.rejected`, `DEADLINE`).
- An assignment ends when the member's intent on that target ends (fulfilled or failed) or its lease runs out
  (expired). The leader hears each ending as the belief `{target}.<assigns>_outcome`.
- `assignments_value()` lists them; a snapshot keeps them.

**A collective that decides for itself** (A5.1 to A5.3; `CollectiveAgent` with `autonomous`, registered with
`register_collective`). Each tick it decides solely from the observations addressed to it (never a member's or
leader's private beliefs; `leader_id` receives escalation reports, A5.1, A5.3), resolving its own archetype and
`DecisionProfile` (subject id or archetype `collective`, with the same `PROVIDER_UNKNOWN` and `PROVIDER_VERSION`
checks as an individual actor) and passing goal selection through the decision point when installed, or using the
reference utility evaluator and reference planner over its active members' capabilities when no profile overrides a
stage, and hands the plan out a step at a time:

- The next step goes to the eligible member with the fewest open intents, then by id, as an assignment in the
  collective's `assignment_scope`. A scope the collective was not delegated is refused (`assignment.rejected`), as
  is a delegation that would close a cycle.
- The recipient answers for itself, by the rule above (`auto_accept`, the default), or a host answers for it
  through `respond_assignment` (`auto_accept: false`).
- At its next turn the member that accepted issues the step as its own intent, under its own lease and
  reservations; the shared plan's record of the step names the intent. A decision point is put the step as the
  member's next action and may decline it.
- The intent's outcome is the assignment's: committed, the step is fulfilled and the next one is handed out;
  ended any other way, the assignment failed. An assignment nobody answered or finished by its deadline expired.
- A declined, failed or expired assignment brings the collective's `failure_policy`: `reassign` (the step goes to
  another member, and is planned around when there is none), `replan` (the step is left out for one lease and the
  plan is made again), `escalate` (the step is suspended, `collective.escalated` is logged and the leader comes to
  believe `<collective>.assignment_escalated`), or `abort` (the collective gives the goal up and leaves it alone
  for one lease).
- The goal, the shared plan with each step's progress, the ledger and the cooldowns are in the snapshot: a
  restored kernel goes on as the uninterrupted one does (`tests/collective_lifecycle.rs`).

**Reservations** (spec 11.3; NEXUS 13). An action's `required_reservations` are acquired as one bundle, in
stable resource order, before its intent is dispatched, and released when the intent ends. Each is a
`nexus::Reservation` (reservation id `<instance>/res.<n>`, intent, owner, quantity 1, expiry at the intent's
deadline, the actor's lease epoch), kept in `active_reservations` with the world that granted it.

- With a registered world that takes reservations (`WorldProvider::takes_reservations`), each is asked of that
  world (`acquire_reservation`, `release_reservation`); what it granted of a bundle it then refuses goes back. A
  world behind the NEXUS contract is given its `nexus::ReservationProvider` with `NexusWorld::with_reservations`;
  the reference graph world is the authority when built `with_reservation_authority()` (a resource
  `<location>.<resource>` is one unit of that stock).
- Alone, the kernel's own `resource_capacities` are the limit, checked for the whole bundle before any is held.
- A refused bundle is `reservation.conflict` and the intent is not issued. Observation mode emits uncommitted
  proposals without acquiring reservations (V-003).
- What is held, both capacity maps, the id counter and the temporal constraints are in the snapshot
  (`tests/reservations.rs`).

**Negotiation** (BA-CAR-001 AN-07; `vocabulary::negotiation`). Two actors settle terms by messages, and each
message is an actor's intent the kernel itself carries out in its tick:

| Action | Parameters |
|---|---|
| `proposal.propose` | `counterparty`; optionally `terms` (a map; omitted, formulated from `offer.<term>.open` preferences), `expires_tick`, `reservations`, `capabilities`, `commit_action`, `max_revisions` |
| `proposal.counter` | `proposal_id`, `revision` (the one it answers), `terms` |
| `proposal.accept` | `proposal_id`, `revision` |
| `proposal.reject` | `proposal_id`; optionally `revision`, `reason` |

- A message enters through `submit_intent`, or the contract's `submit` (its operation id is its identity), and is
  closed with an outcome: `committed`, or `rejected` with why. `take_dispatched` never hands one to an executor.
  The same message twice, under one id or as a retry with the same idempotency key, is done once; an answer that
  names a revision no longer on the table is refused (`STALE_REVISION`).
- What one party put reaches the other as an observation: it comes to believe `<proposal>.proposal_offer`, a map
  of `revision`, `by` and `terms`.
- The party whose authorisation is awaited answers for itself once it has perceived the terms. The reference rule
  reads its own preferences: an integer term lies between `offer.<term>.min` and `offer.<term>.max`. Terms within
  its limits it accepts; terms outside them it revises to its own nearest limit while the proposal may still be
  revised (`max_revisions`, 8 unless named), and then rejects; without a capability the proposal requires it
  rejects. A decision point is put the choice first (`DecisionRequest::Proposal`, the rule's answer first); no
  answer leaves the proposal open.
- The reservations a proposal names are held from the offer until it is rejected, expires or is committed.
- A commitment needs both parties' authorisation of the same revision, each holding the required capabilities.
  A proposal that names a `commit_action` is then put to the world: that action goes out as the proposer's own
  intent (`proposal_id`, `counterparty`, `terms`), and the commitment is effective only when its outcome is
  committed; any other outcome rejects the proposal with the outcome's reason.
- Opening terms are taken from the message's `terms` map when supplied (by the host or a decision provider). When
  `terms` is omitted (such as when an actor opens `proposal.propose` as a step of its own plan), `message_propose`
  formulates the opening terms from the proposer's integer preferences matching `offer.<term>.open`; if neither
  explicit `terms` nor any `offer.<term>.open` preference is present, the proposal is refused (`InvalidSchema`).
- The ledger (`negotiations`: proposals, message keys, commitments, counters) is in the hashed state and the
  snapshot (`tests/negotiation.rs`).

**Work on offer** (spec 14.3). `affordance_perception()` returns three sensor rules. An event that describes an
opportunity (a payload with `offer` and `available`, usually `action` and `place`) tells whoever may perceive it
that the offer is `available`, what it `offers`, and where it is `at`. An action parameter can then be aimed with
further beliefs:

```json
{"name": "target", "believed": "available", "equals": true, "also": {"offers": "example:trade", "at": "$location"}}
```

`$location` is where the agent is. `affordances(agent)` lists what an agent currently knows of.

Tests: `tests/life.rs`.

## The operation journal's limit and retention (`src/kernel.rs`)

- `KernelConfig::max_outstanding_requests` counts the intents whose outcome is not yet known. An intent that has
  closed stays in the journal and does not count against it. At the limit no new intent is issued, and nothing is
  reserved for one.
- Nothing is removed from the journal unless the host sets a retention rule: `journal_retention_ticks: Some(n)`
  keeps a closed intent, the id of the outcome that closed it and the receipt it was submitted under for `n` ticks
  after it closed, then removes them. Inside the window a repeated outcome or submission is recognised; past it a
  repeated submission is new work and a repeated outcome names an unknown intent and is refused. An open intent
  is never removed. Intent ids are not reused whatever was removed. A host that replays operations after a restore
  sets `n` no shorter than the span it may replay.
- `open_intent_counts()` says how many intents each actor has open; the reference task module
  (`assign_tasks`) scores them as the actor's existing obligations. `registered_executors()` lists the executors
  the host registered.

Tests: `tests/journal.rs`.

## The decision journal across a save (`src/kernel.rs`)

- The decision journal is what the kernel serves as `nexus::journal::DECISION` (`read_events`, `get_frontier`):
  its events, numbered `animus:ev:<sequence>` from 1, and the head, the sequence the last event took. It keeps the
  newest `max_event_log` events (4096 by default); a cursor before what it keeps is a retention gap, refused with
  `HISTORY_GAP` (a cursor past the head is `STALE_CURSOR`). Each event carries `cause_event_ids`: the world events a
  projection or a decision rested on, the decision events before it, and the event references an outcome or a
  narrative request named (NEXUS §10).
- Since snapshot schema 3 the journal is in the snapshot (`journal`: `head` and `events`). A kernel restored into a
  new instance, as a host's load does, answers a reader's cursor from before the save as the saved kernel would, and
  numbers its next event on from the saved head: an id or a sequence is never issued twice (NEXUS §10, §18).
- The journal is not in the state hash (`kernel::UNHASHED`, with the intent explanations): a refusal that changes
  nothing still writes to it. Compare journals by reading them.
- A snapshot of schema 2 or before has no journal. A kernel restored from one keeps the head it had and starts an
  empty journal there.
- Schema 3 also saves the accepted result ledger (`decision_records`: each call a host's decision provider answered,
  addendum A12), the world's answers to the belief and goal puts the kernel made (`put_receipts`: a put already
  answered is not made again after a load), and each actor's last goal evaluation (`goal_choices`, which the
  explanation of a later intent cites; out of the state hash). A host still takes the records with
  `take_decision_records` to write them beside a run for replay.
- A replay answers from the records through `decision::RecordedProvider`, which stands for one provider at one
  version (addendum A12: "Recorded results must match job identity, input context, and provider version"): the one
  the host names (`RecordedProvider::with_version`) or the one all the ledger's records share (`new`). A record of
  another version is refused (`REPLAY_MISMATCH`, naming both), and a ledger that mixes versions and names none
  answers nothing.
- Each recorded answer is consumed exactly once (BA-CAR-002 SYS-R03.T3; NEXUS §19: "Do not reuse a result for a
  different request or binding"): a second lookup of an already-consumed record is a `ReplayMismatch`, and a failed
  lookup consumes nothing. `RecordedProvider::unconsumed_records` (and `_for_tick`), `consumed_count`,
  `all_consumed` and `verify_all_consumed` say what a replay has not used; `AnimusKernel::unconsumed_decision_records`
  reports the same across every registered provider, so a host can tell an injected extra answer from an exact
  replay.

Tests: `tests/resume.rs` (`a_restored_kernel_continues_its_decision_journal_under_the_same_ids_and_sequences`),
`tests/decision_profiles.rs` (`the_accepted_result_ledger_survives_a_restore_and_the_bound_drops_from_it_as_before`,
`sys_r03_t3_recorded_provider_consumes_each_answer_exactly_once_and_reports_unconsumed_records`),
`tests/snapshot_fields.rs`.

## The order observations are delivered in (`src/kernel.rs`)

- What the kernel has taken and could not deliver yet is carried: committed world events it has read
  (`deferred_events`, bounded by `max_carried_events`: at the limit no further events are read, the cursor stays
  put, nothing is lost and `observation.backlog` is logged) and observations it made itself
  (`deferred_observations`). Carried work is delivered in the order it happened, before anything newer.
- `push_observation` (and an `observation` message through the C ABI) queues into a separate fair host lane
  (`host_inbox`), bounded at `max_queue_depth.max(1)` (so `max_queue_depth` 0 counts as 1: one host observation
  waits per step and a second before the next step is refused with backpressure, `WorkLimitReached` /
  `AL_BACKPRESSURE`). Carried world work does not block `push_observation`, and host offers do not starve carried
  work: each step delivers that pass's carried observations and then drains `host_inbox`, both in order.
- An observation accepted by `push_observation` while a provisional decision transaction is prepared is retained
  (`host_offered_in_tx`) and survives if that transaction is aborted.

Tests: `tests/gap.rs`.

## Decision transactions (`src/kernel.rs`)

What a decision collection changes is provisional under its transaction id until `commit_decisions`
(`commit_provisional`); `abort_decisions` puts the kernel back as it was before the collection. The kernel is in
one transaction at a time. If a collection begins while the one before is still undecided, that one was not
committed: it is discarded as an abort discards it, the event `transaction.discarded` names it, and it does not stay
prepared. A caller that collects directly commits each collection whose tick stood.

Tests: `tests/provisional.rs`, `tests/addendum_01.rs`.

## Messages through the C ABI (`src/abi.rs`)

`al_receive` takes four kinds of message, told apart by `type`; anything else is `AL_UNSUPPORTED`.

`al_restore` refuses a snapshot that is not JSON or whose checksum does not match (`AL_INVALID_ARGUMENT`) and one
of a schema version this library does not read (`AL_UNSUPPORTED`), each leaving the instance exactly as it was
(spec 17: "Reject incompatible state without changing the source snapshot"; the compiled client in `tests/c_smoke.c`
checks both).

- `agent.create`: creates an actor; `al_poll` then returns `agent.created`.
- `observation`: one observation for one recipient (`recipient`, `subject`, `predicate`, `value`, and optionally
  `tick`, `source`, `confidence`, `expiry_tick`, `evidence`). It is a belief after the next step. A full queue
  answers `AL_BACKPRESSURE` and a recipient the kernel does not hold `AL_NOT_FOUND`.
- `outcome`: an executor's report on an intent (`intent_id`, `outcome_id`, `status`; a terminal one also
  `completion_tick` and `reason_code`; optionally `effects`, `event_refs`). With `executor_id` and
  `execution_epoch` the reporter is checked against the actor's lease, and one that does not hold it is
  `AL_CONFLICT`. One that names nobody is taken as the word of the executor the intent went to; after a hand-over
  moved the intent to a new lease it could be the fenced executor's, and is `AL_CONFLICT` (`outcome.rejected`,
  `REPORTER_REQUIRED`), so the new executor names itself. An unknown intent is `AL_NOT_FOUND`. The same outcome
  again changes nothing.
- `interrupt`: urgent work (`agent_id`, `conflict_scope`, `cause`; specification 15, addendum A4.5). The actor's
  activities in the scope are suspended: an intent of theirs that no executor has taken is withdrawn, the executor of
  an interruptible one under way is asked to stop it, and an action under way whose definition is not interruptible
  runs to its outcome (see "Interruption" below). An activity in the scope that cannot be interrupted refuses the
  whole message with `AL_INVALID_STATE` and nothing changed; a missing field is `AL_INVALID_ARGUMENT`, an unknown
  actor `AL_NOT_FOUND`.

`al_step` puts each intent it dispatched on the outbound queue once, as an `intent` message in the fields of the
intent envelope (specification 11.1) with its `executor_id`, and each stop asked of an executor once, as a `cancel`
message (`intent_id`, `reason`); `al_poll` returns them in order.

## Expected revisions (`src/kernel.rs`)

A plan step's intent names, in `expected_revisions`, the revision of every world a fact of its binding or its
preconditions came from, by the world's instance id, as the kernel last read that world to its head
(`WorldProvider::head`, or the frontier of the journal page through the contract) and perceived all of it
(specification 4.3: "Include expected revisions in commands"; 11.1). The world compares its own revision and refuses
a stale command with `REVISION_CONFLICT`, changing nothing (EDICT does). The intent the composition submits carries
the same map. A refusal with that code is not a refusal of the step: it does not cool down and the plan stands; the
actor re-reads the world, the step's binding is checked against what it then believes, and the step goes out again
under the new revision, or the actor replans when the binding no longer holds (specification 18: "Refresh facts and
revalidate"). The revision is read again at every decision point (each tick's poll, each collection) and is not
saved; while events the kernel read from a world are still carried for want of room, or its read stopped short of
the head, a step resting on that world's facts waits for the next read. A step resting on nothing a world said names
no revision. An actor's own action that a host submits through the provider contract (`Provider::submit`) keeps the
revisions its envelope names: the kernel's journal holds them, and the intent the composition collects and the one an
executor is handed (`take_dispatched`, written by `al_step` for `al_poll`) carry them on; a submission that names none
carries none. Tests: `tests/expected_revisions.rs`.

The ABI has no message that carries content: a host that uses only the C ABI cannot give the kernel goals or
actions.

Tests: `tests/abi.rs`.

## Interruption (`src/motivation.rs`, `src/kernel.rs`)

A goal's and an action's `interruptible` (specification 9.2: "A critical interruption must cancel or suspend only
actions that permit interruption. An uninterruptible operation must finish or reach a declared safe boundary before
the next conflicting action begins"). Both default to `true`, which behaves as before.

- **A goal** that is not interruptible holds its subject, an actor or a collective, from the moment it is taken up
  until its boundary: it is met (the subject believes its desired state), it is no longer eligible, it is no longer
  among the subject's goals (the world ended it, or the profile no longer offers it), or it failed (its plan stage
  proved that no plan reaches it: `PROVEN_INFEASIBLE`, or within its window `INFEASIBLE_TEMPORAL` or
  `DEADLINE_EXCEEDED`; a spent search budget proves nothing). While it holds, no goal of a higher priority class or a
  higher utility replaces it: the goal stage is not run, so neither its provider nor the decision point is put the
  choice (addendum A6.4: "Give applicable hard constraints and interruption rules precedence over scores"), and
  `goal.held` (`UNINTERRUPTIBLE`, with `instead_of` in its detail) names the goal the scores would have taken. The
  decision point still chooses the next action. An assignment the member may decline is declined (`UNINTERRUPTIBLE`)
  whatever its priority, and the step of one it accepted (a compulsory one) waits for the boundary. The failure is
  kept on the subject's record (`AgentRecord::failed_goal`, `CollectiveAgent::failed_goal`), saved with it, and
  cleared when a plan for the goal is made or another goal is taken up. `motivation::held_goal` is the rule;
  `select_goal` applies it before `select_goal_by_score`.
- **An action** that is not interruptible, once an executor has taken it, is not asked to stop by urgent work
  (`interrupt_for_urgent`, the `interrupt` message): it runs to its outcome, which counts as the activity's progress,
  and the activity waits for it, suspending; `interruption.deferred` (`UNINTERRUPTIBLE`) names it. One no executor has
  taken has not begun and is withdrawn as any other. Nothing else the actor would send goes out while it runs.

Tests: `tests/interruptible.rs`.

## Shared vocabulary (`src/vocabulary.rs`)

The names ANIMUS shares with the world, the narrative and the host are symbols in a `nexus::Vocabulary` (NEXUS
specification 15). ANIMUS lists them and checks them. It does not need a vocabulary to run.

- `builtin_vocabulary()`: the names the kernel itself defines, owned by `animus:core`. The event types it logs, the
  `agent.create` and `agent.created` messages of the C ABI, and the predicates `location`, `open`, `available`,
  `offers` and `at`.
- `reference_world_vocabulary()`: the names of the optional reference graph world, owned by
  `animus:reference_world`: the five commands it accepts and the six event types it emits. They are a world's
  names. Add them only when the reference world fills the world slot.
- `AgentPackage::references()`: every shared name a package uses, as `{kind, id, at}`, where `at` is
  `<section>/<definition id>`. A package names predicates (the part of a fact key after its last dot), actions,
  the event types its perception rules match, and capabilities.
- `AgentPackage::check_vocabulary(&vocabulary)`: fails with `UNKNOWN_REFERENCE` and lists every use that names
  nothing. `from_value_with_vocabulary` and `instantiate_with_vocabulary` load and start a package with that check.
  The vocabulary must hold the built-ins for the kernel's own names to resolve.
- `from_value` and `instantiate` are unchanged and ask for no vocabulary.

Not shared symbols, so not listed: needs, goals, rules, profiles and collectives (private to the kernel), and agents,
subjects, places and groups (single entities).

Tests: `tests/vocabulary.rs`.

## Memberships and capabilities are the world's (`src/kernel.rs`)

NEXUS specification 7 and addendum A3, A5.1 and A8: with a world registered, an actor's memberships and the
capabilities that decide whether an action is allowed are the world's, and `AgentRecord.memberships` and
`.capabilities` are a projection of them, as the relationship summaries in `BeliefStore` are. Without a world
they are the kernel's own, and nothing touches them.

- Written from what the world commits: `membership.started` and `membership.ended` (what `core:add_member` and
  `core:remove_member` commit; the institution and the individual are the subjects) take up or lay down the
  institution for the actor that is the individual; `authority.granted` and `authority.revoked` (what
  `core:grant_authority` and `core:revoke_authority` commit) add or remove the `action` each names for the actor
  that is the grant's subject. A `deny` removes. An event the actor may not see writes nothing. A grant to an
  institution or an office is not the actor's: who inherits a grant is the world's rule.
- A grant event must say which `action` it is about. EDICT's today carry `id` and `effect` only, and no shared
  query reaches a grant record, so from them the kernel learns nothing and guesses nothing.
- Changed only by asking the world, through the provider contract: `request_membership` and
  `request_membership_end`, `request_capability_grant` and `request_capability_revoke` submit the world's own
  commands under the actor's world entity. The projection moves when the world commits and the actor perceives
  it, never before. Observation mode issues none of them (V-003).
- `membership.projected` and `capability.projected` are logged, with the institution or the action as the
  correlation id and `STARTED`, `ENDED`, `ALLOW`, `DENY` or `REVOKED` as the reason.

Tests: `tests/membership.rs`, `tests/capabilities.rs`, against a world that is not EDICT.

## Persistent beliefs are the world's (`src/kernel.rs`)

NEXUS specification 7 and addendum A3, A6.2 and A11: a world whose descriptor declares the `agent.beliefs` family
owns every actor's persistent beliefs, and the kernel's belief store is then a projection of them. Without such a
world (the reference graph world, a world of facts, no world at all) the store is the kernel's own, as it always
was, and nothing is put anywhere.

- Asked, not copied: `request_belief_update` submits the world's own `core:set_belief` (the holder is the actor's
  world entity; the proposition is `{subject, predicate, value}`, with the confidence, the source and the channel).
  The kernel puts it itself when an observation forms or confirms an actor's belief (source: the observation's
  source; channel: the perception rule, or the channel its sensor recorded) and when an inference rule forms or
  changes one (source: the rule id; channel: `inference`), under `<instance>:belief:<agent>:<subject>:<predicate>:
  <tick>`, so a replay resubmits the same id and the world answers from its receipts (NEXUS §9). The answers are
  kept in `belief_receipts`; a refused one leaves the local belief as it is and is not asked again in the tick.
  Belief fade is not put: it is the kernel's working state, and the world's record keeps the last committed
  confidence. Observation mode issues none of them (V-003).
- Written from what the world commits: `belief.updated`, scoped to the holder's `belief:<entity>` policy, rewrites
  the holder's belief for its subject and predicate with the world's value, confidence, sources, tick (sources are
  kept when the event carries none, as EDICT's today do). A changed value marks the plan for validation.
  `belief.projected` is logged, `CHANGED` or `CONFIRMED`.
- Taken up beside the stream (spec 6.3): when such a world is registered, when an actor with a world entity is
  created while one is registered, and on a restore with one present, each actor's beliefs are read from the
  world's answer to `SharedQuery::Beliefs` through the kernel's registered observer. Where that observer may not
  read the holder's policy, nothing is written.
- Who an event may reach is decided per actor (I-06): its observer holds its own `belief:<entity>` policy and the
  policies the host granted (`AgentRecord::observer_policies`, set with `set_agent_observer_policies` or given to
  `agent.create`), and nothing else.

Tests: `tests/beliefs_world.rs`, against a world that is not EDICT.

## Persistent goals are the world's (`src/kernel.rs`)

NEXUS specification 7 and addendum A3 and A11: a world whose descriptor declares the `agent.goals` family owns
every actor's persistent goals, and the kernel's `current_goal` is then a projection of them. Without such a
world (the reference graph world, a world of facts, no world at all) the kernel's own goal is the record, as it
always was, and nothing is put anywhere.

- Asked, not copied: `request_goal_update` submits the world's own `core:set_goal` (the individual is the actor's
  world entity and the name is the goal; with `status: cancelled` it cancels the actor's current goal by name,
  and with no current goal nothing is sent). The kernel puts it itself when it selects a goal for an actor with a
  world entity, cancelling the goal the actor leaves before it sets the new one, under
  `<instance>:goal:<agent>:<name>:set:<tick>` and `...:cancel:<tick>`, so a replay resubmits the same id and the
  world answers from its receipts (NEXUS §9). The answers are kept in `goal_receipts` and logged as `goal.put`
  with the receipt's code; a refused one leaves the local goal as it is and is not asked again while the goal
  stands. Observation mode issues none of them (V-003).
- Written from what the world commits: `goal.set` for the actor's world entity, naming a goal the kernel has a
  definition for, makes it the actor's current goal from the event's tick; a name it has no definition for is
  logged `goal.unknown` and not adopted, since it cannot plan it. `goal.cancelled`, `goal.completed` and
  `goal.expired` for the actor's current goal clear it: the world's word is final for whether the actor still
  pursues the goal. Each marks the plan for validation and wakes the actor, and is logged `goal.projected` with
  `SET`, `CANCELLED`, `COMPLETED` or `EXPIRED`.
- Ended, or only left: a goal the world ended for an actor, its current one or not, is kept on the actor's record
  (`AgentRecord::ended_goals`, saved) and is not the actor's own choice again until the world sets it. A goal the
  actor left for another is not ended: the `goal.cancelled` that answers the kernel's own `...:cancel:<tick>` put
  is known by its correlation id (NEXUS §10), and the actor may come back to that goal, so a day of rest, work and
  rest again goes round. A world must therefore name the operation on the events it commits for it: where it does
  not, every cancel counts as the world's word.
- Taken up beside the stream (spec 6.3): when such a world is registered, when an actor with a world entity is
  created while one is registered, and on a restore with one present, the actor's goal is read from the world's
  answer to `SharedQuery::Goals` through the kernel's registered observer: the first goal listed active, among
  those the kernel has a definition for, becomes the actor's when it has none. Where that observer may not read
  the answer, nothing is written.

Tests: `tests/goals_world.rs`, against a world that is not EDICT.


## Calibration (`src/calibration.rs`)

Spec 14.4 and A10: an action should end the same way about as often, and take about as long, whether the simulation
resolves it or a host carries it out. Both sides are outcome records, `{action, ok, code, duration, measures}`.

- `OutcomeSummary::of(action, records)`: success rate and each code's frequency per thousand, mean duration and
  the mean of each measure in thousandths.
- `CalibrationCheck { action, min_samples, max_success_delta, max_duration_delta, max_code_delta, measures, exact }`
  compares two summaries and lists every comparison with both values, the difference and what was allowed. The
  exact measures and the two bounded tolerances go through `CalibrationFixture::verify`.
- Fewer than `min_samples` outcomes on either side fails: it is a failure to measure, not a pass.

Tests: `tests/calibration.rs`. SCRIBE gathers the two sides (a living run over seeds, and a game's saved telemetry).
