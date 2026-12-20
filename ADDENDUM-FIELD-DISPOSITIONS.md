# Addendum A4, A5 and A8 field disposition

BA-CAR-002 AN-R01.T5. This is a runtime inventory, not an approval to defer a mandatory field. **Stored only** means a value round-trips but its specified semantics are not built. **Owner approval pending** is not a waiver. A world-owned fact, resource, relationship or action-eligibility permission stays with the world. ANIMUS keeps its own agency records and uses committed events, intents and receipts. Lifecycle choice, scoring, and policy/formula languages remain subject to AGENTS.md rule 3 and D4(a)/D5; a host can supply domain choices without requiring a specific engine.

**Read this first (2026-12-17).** Decision D11 in `blackaxiom-nexus/ARCHITECTURE.md` restated rule 3 and withdrew D4 and
the "no formula" part of D5. A row below that gives "rule 3", "D4(a)" or "D5" as its reason is no longer held back by a
ruling: the field is **specified and not built**. "Owner approval pending" for an omission that rested only on those
reasons is no longer pending. The decision points stay, so a host can still answer in the kernel's place. Rows that cite
rule 1 or rule 2 are unchanged. The rows themselves have not been reworded.

Evidence shorthand (paths are relative to this repository):

- **Start** — `tests/activities_content.rs::with_definitions_loaded_an_activity_must_name_one_the_actor_may_carry_out`.
- **Definition** — `tests/activities_content.rs::an_activity_definition_and_a_routine_are_content_and_round_trip`.
- **Progress** — `tests/activities_content.rs::a_committed_outcome_of_the_activity_counts_toward_its_progress`.
- **Routine** — `tests/activities_content.rs::a_routine_registers_for_every_actor_it_names_and_its_occurrences_carry_the_definition`; `tests/addendum_01.rs::an_v023_v024_v025_activities_interrupt_resume_and_recurrence`.
- **Resume** — `tests/temporal_constraints.rs::an_interrupted_activity_resumes_from_its_confirmed_progress_without_repeating_committed_work`; `tests/interruptible.rs::a_held_goal_and_an_action_running_to_its_outcome_survive_a_save_and_a_restore`.
- **Snapshot** — `tests/snapshot_fields.rs::a_fixture_with_every_persistent_field_set_restores_equivalent` (persistence only).
- **Assignment** — `tests/collective_lifecycle.rs::each_recipient_answers_its_assignment_itself_and_the_accepted_step_is_its_own_intent`.
- **Authority** — `tests/collective_lifecycle.rs::delegation_needs_membership_stays_within_its_limits_and_a_world_authority_validates_the_scope`; `::a_compulsory_assignment_requires_explicit_domain_authority`.
- **Expiry** — `tests/collective_lifecycle.rs::an_expired_assignment_is_refused_with_its_reason_and_changes_nothing`; `::an_unanswered_assignment_expires_and_one_answered_from_outside_is_worked`.
- **Memory** — `tests/memory.rs::a_relationship_update_is_asked_of_the_world_and_the_summary_follows_its_commit`; `::a_host_answers_from_memory_and_the_kernel_steps_with_it`; `::a_dealing_the_actor_may_not_see_does_not_touch_its_summary`.

| Section | Field or behavior | Disposition and evidence |
|---|---|---|
| A4.1 | Definition ID | Built: resolves loaded definitions (Start, Definition). |
| A4.1 | Definition version | Built as authored data (Definition); the content hash pins it on restore. |
| A4.1 | Permitted subject types | Built: archetype restriction (Start). |
| A4.1 | Required capabilities | Built: admission and resume checks (Start, Resume). |
| A4.1 | Eligibility condition | Built only for subject/capability/scope checks (Start); no general condition evaluator, rule 3/D5. |
| A4.1 | Start condition | Same structural checks (Start); no separate authored condition evaluator, rule 3/D5. |
| A4.1 | Continuation condition | Not built as an authored condition; rule 3/D5, use the host's decision path. |
| A4.1 | Suspension condition | Built for urgent interruption and safe boundaries (Resume); no authored condition language, rule 3/D5. |
| A4.1 | Resumption condition | Built for revalidation and conflict checks (Resume); no authored condition language, rule 3/D5. |
| A4.1 | Completion condition | Built for reaching required confirmed units (Progress); no additional authored condition language, rule 3/D5. |
| A4.1 | Failure condition | Not built as an authored condition; rule 3/D5, committed action outcome and host choice remain separate. |
| A4.1 | Required roles | Not built; only a subject is modeled. Static role declarations do not themselves require a policy language; owner approval pending for this omission. |
| A4.1 | Participant cardinalities | Not built; owner approval pending. |
| A4.1 | Participant assignment rules | Not built; participant choice belongs to the host or a decision provider, rule 3/D5. |
| A4.1 | Progress schema | Built only as fixed units (Progress); no authored schema; owner approval pending. |
| A4.1 | Progress units | Built: distinct estimated and confirmed units; committed work counts from outcomes (Progress, Resume). |
| A4.1 | Progress update authority | Built for committed outcomes and executor epoch fencing (`tests/handoff.rs::int_02_t1_handoff_preserves_intent_and_activity_confirmed_progress_under_new_epoch_and_fences_old_executor`); no separate authored authority field, owner approval pending. |
| A4.1 | Required resources | Not built at the activity-definition level; action requirements are separate and validated by the resource authority. Owner approval pending. |
| A4.1 | Required reservations | Not built at the activity-definition level; existing action reservation admission/release is tested in `tests/reservations.rs`. Owner approval pending. |
| A4.1 | Conflict scopes | Built: scoped admission and capacity (Start, `tests/temporal_constraints.rs::concurrent_activities_respect_shared_resource_and_execution_constraints`). |
| A4.1 | Goal references | Built: definition goals are copied to occurrences and relate committed progress to the activity (Routine, Progress). |
| A4.1 | Routine references | Built in the reverse direction: a routine names one activity definition (Routine); no duplicate reverse list, rule 2. |
| A4.1 | Commitment references | No definition field; instance refs persist but no kernel enforcement. Owner approval pending for a binding to the responsible authority. |
| A4.1 | Interruption boundaries | Built for interruptibility and actions that must finish (Resume); no other authored boundary language, rule 3/D5. |
| A4.1 | Cancellation effects | Built for coordinated cancellation and reservation release to the owner (Resume); not an effect language, rule 3. |
| A4.1 | Deadline policy | No such activity-definition field; goal/action deadlines are separate. Owner approval pending for a plain activity deadline; no policy language (D5). |
| A4.1 | Retry policy | Not built; the host chooses retry/wait/fallback, rule 3/D5. |
| A4.1 | Abandonment policy | Not built; the host decides whether to abandon (rule 3/D5); owner approval pending for the missing runtime transition. |
| A4.1 | Permitted decision profiles | Not built for activities; decision profiles are resolved for the subject. Owner approval pending for activity-specific constraints without extending frozen selection (D4(a)). |
| A4.1 | Permitted execution profiles | Not built as an activity field; current executor leases and handoff are distinct. Owner approval pending. |
| A4.2 | Activity ID | Built: stable across interrupt/restore (Resume, Routine). |
| A4.2 | Definition ID | Built (Start, Routine). |
| A4.2 | Subject ID | Built (Start, Routine). |
| A4.2 | Goal refs | Built (Routine, Progress, Snapshot). |
| A4.2 | Commitment refs | Stored only (Snapshot); owner approval pending for runtime semantics. |
| A4.2 | Participants with role and agent ID | Not built; the single subject is not a participant roster. Owner approval pending. |
| A4.2 | Status | Built for exercised paths (Start, Progress, Resume); see A4.3 for gaps. |
| A4.2 | Created tick | Stored on construction and restored (Routine, Snapshot). |
| A4.2 | Progress (estimated, confirmed, required units) | Built for committed progress and the completion threshold (Progress, Resume). |
| A4.2 | Active plan ID | Stored only; no complete runtime maintenance of this reference. Owner approval pending. |
| A4.2 | Active intent IDs | Built (Resume, Snapshot, handoff test above). |
| A4.2 | Reservation refs | Built as activity links carried with outstanding work (Snapshot, Resume); authoritative reservations remain the owner's. |
| A4.2 | Next wake tick | Stored only, not consumed by scheduler (Snapshot); owner approval pending. |
| A4.2 | Revision | Built for transition/progress changes and restored (Progress, Snapshot). |
| A4.3 | Proposed → active | Built (Start); rejected admission logs/refuses rather than persisting a rejected instance. |
| A4.3 | Proposed → rejected | No retained terminal record on admission refusal; owner approval pending. |
| A4.3 | Proposed → cancelled | Enum only, no runtime lifecycle path that retains this disposition; owner approval pending. |
| A4.3 | Active → suspending → suspended | Built: pending executor outcome, then reconciliation (Resume). |
| A4.3 | Active/suspending → completed | Built when committed work reaches threshold (Progress, Resume). |
| A4.3 | Failed | Schema supports it; no authored activity failure condition or complete pinning proof of the lifecycle paths. Owner approval pending. |
| A4.3 | Suspended → active | Built, including revalidation and no replay of confirmed work (Resume). |
| A4.3 | Abandoning | Enum only, no runtime transition with outstanding-intent reconciliation; owner approval pending. D5 prohibits an internal abandonment chooser, not a host-authorized transition. |
| A4.3 | Abandoned | Enum only, no runtime path finalizes abandonment; owner approval pending. |
| A4.3 | Terminal history | Built for completion (Progress, Snapshot); no claim for the unbuilt terminal paths. |
| A4.4 | Recurrence condition | Built for time interval (Routine); event trigger not built; owner approval pending. No event condition language (rule 3/D5). |
| A4.4 | Activity template | Built (Routine). |
| A4.4 | Start window | Not built; owner approval pending for a time bound (not a policy language). |
| A4.4 | Missed-occurrence policy | No authored policy; runtime skips at overlap (Routine). Rule 3/D5 for choosing; owner approval pending for missing external disposition contract. |
| A4.4 | Maximum overlap | Built as structural limit (Routine); no authored overflow chooser (D5). |
| A4.4 | Next evaluation time | Built as persistent recurrence cursor (Routine, Snapshot). |
| A4.4 | Occurrence key | Built: no duplicate after restore (Routine). |
| A4.5 | Multiple concurrent activities | Built when capacity/exclusivity permit (`tests/temporal_constraints.rs::concurrent_activities_respect_shared_resource_and_execution_constraints`). |
| A4.5 | Primary goal projection | Built as `current_goal` (`tests/goals_world.rs`, `tests/interruptible.rs`). |
| A4.5 | Additional goals in a versioned component | Not built; activity goal refs are not an authoritative goal component. Owner approval pending; rule 2 forbids a duplicate of world-owned goals. |
| A4.5 | Capacity and exclusivity | Built (Start, concurrent-activities test above). |
| A4.5 | Suspended activity limit | Not built; owner approval pending for a numeric bound. |
| A4.5 | Disposition at limit | Not built; would be a host/decision-provider choice, rule 3/D5, not kernel policy. |
| A5.1 | Subject ID | Built (Assignment, Snapshot). |
| A5.1 | Member references | Built (Authority); membership is not itself authority to force assignments. |
| A5.1 | Membership revision | Collective revision stored (Snapshot), not a separately validated world membership frontier; owner approval pending for remaining semantics. |
| A5.1 | Governance / assignment policy | Built for the existing scoped delegation and failure choices (`tests/collective_lifecycle.rs::a_failed_step_brings_the_configured_response`); no new policy language (rule 3/D4(a)/D5). |
| A5.1 | Collective goals | Built (Assignment, Snapshot). |
| A5.1 | Shared observations | Built (Assignment); no implicit read of member private beliefs. |
| A5.1 | Decision profile | Built (`tests/collective_lifecycle.rs`, collective profile tests); external replacement remains optional. |
| A5.1 | Capability references | Built as constrained collective candidates and projected grants (Authority, Assignment); no copy of member inventory. |
| A5.1 | Delegated authority | Built (Authority, Snapshot). |
| A5.1 | Assignment ledger | Built (Assignment, Expiry, Snapshot). |
| A5.2 | Issuer | Built (Authority). |
| A5.2 | Recipient | Built (Authority, Assignment). |
| A5.2 | Activity or goal | Built as named work (`activity_def_id`, including the shared-plan action step; Assignment); no separate typed goal target, owner approval pending. |
| A5.2 | Scope | Built (Authority). |
| A5.2 | Priority class | Built (Assignment, `tests/interruptible.rs::an_assignment_does_not_draw_an_actor_off_its_held_goal`). |
| A5.2 | Required resources | Not built as a field on the proposal; the recipient's work still uses the action reservation path. Owner approval pending. |
| A5.2 | Acceptance condition | Built as recipient decision request and authorized compulsion (Assignment, Authority); no expression field, rule 3/D5. |
| A5.2 | Deadline | Built for admission and expiry (Expiry). |
| A5.2 | Revocation condition | Not built; explicit transition is not a condition. Rule 3/D5 for choosing; owner approval pending for missing host-facing contract. |
| A5.2 | Cause | Built: proposal retains cause (Assignment) and journal entries retain disposition reason (Expiry). |
| A5.2 | Compulsory authority | Built (Authority); normal scope and named compulsion are distinct rights. |
| A5.2 | Proposed / accepted / declined / active | Built (Assignment, Authority). |
| A5.2 | Suspended | Schema transition exists; no exercised automatic suspension path for the assignment itself, owner approval pending. |
| A5.2 | Fulfilled / failed | Built (Assignment, `tests/collective_lifecycle.rs::a_failed_step_brings_the_configured_response`). |
| A5.2 | Revoked | Built as explicit transition (Snapshot); no automatic revocation conditions. |
| A5.2 | Expired | Built (Expiry). |
| A5.2 | Acceptance operation receipt | Not built; `assignment.accepted` is a journal event, not a NEXUS receipt. Owner approval pending for omission; use the existing receipt contract, not a second one (rule 2). |
| A5.2 | Terminal operation receipt | Not built; same distinction and ruling as acceptance receipt. |
| A5.3 | Shared plan and per-subject progress | Built (Assignment, Snapshot). |
| A5.3 | Task dependency conditions | Ordered shared steps built (Assignment); no authored dependency-condition field, rule 3/D5. |
| A5.3 | Resource claims | Built on the execution path, through the resource owner when present (`tests/reservations.rs`); no separate collective inventory (rule 2). |
| A5.3 | Stable allocation | Built (Assignment, `tests/life.rs`); existing ranking logic is not extended (D4(a)). |
| A5.3 | Custom assignment provider | Recipient answer can be replaced (Assignment); no custom allocation stage wired in. D5 supplies the host-message shape; no engine link (D1/rule 1), owner approval pending for omission. |
| A5.3 | Upward outcome report / downward assignment | Built (Assignment, failure-response test above). |
| A8 | Adaptation stage | Built (2026-12-19): an authored learning rule is applied as its evidence is delivered (`src/learning.rs`, `AnimusKernel::learn`; `tests/learning.rs`). Optional: without rules nothing adapts. |
| A8 | Rule ID and output field | Built: `learning_rules[].id`, and the sensor's `subject` and `predicate`. The output is the actor's own belief. |
| A8 | Rule inputs | Built: one event type, `value` as the evidence, and the facts in `given`. |
| A8 | Owner | Built: each recipient owns its own estimate, held as its belief and put to the world where the world owns beliefs. World relationship authority is enforced through a separate update path (Memory); no duplicate store (rule 2). |
| A8 | Update formula | Built: the reference formula, `AdaptationRule::step`, shared by the host-called engine and the authored rules. There is no formula language. |
| A8 | Bounds | Built: `min`, `max`; a rule that could never move its estimate is refused. |
| A8 | Rate | Built: `rate`, 1 to 1000 per thousand of the distance. |
| A8 | Retention policy | Built: `keep_evidence_ticks` (`evidence_is_remembered_as_long_as_the_rule_says`). Keys a host applies through `AdaptationEngine::adapt` are kept. |
| A8 | Provenance | Built: the belief's evidence carries the rule, the event, `from`, `toward` and the declared `evidence_fields`. Also for committed relationship evidence (Memory). |
| A8 | Idempotency key (rule, subject, source) | Built and persisted, for authored rules (the actor is the subject, the event the source) and for the host-called engine (Snapshot). |
| A8 | Relationship assessment | Built as authorized decision input (Memory); no autonomous formula extension (D4(a)/D5). |
| A8 | Relationship write authority | Built: request to the world, projection from its commit (Memory). |
| A8 | Skills | Not built as a separately registered persistent schema; owner approval pending for a shared/world-backed representation. No new authoritative local store (rule 2). |
| A8 | Habits | Not built as registered schemas; owner approval pending for private host/provider-owned state, without a policy language (D5). |
| A8 | Dispositions | Not built as registered schemas; owner approval pending, same boundary as habits. |
| A8 | Preference versus capability / eligibility approval | Built: separate actor fields; capability grants/revocations follow world authority (`tests/capabilities.rs`, Snapshot). No skill-triggered permission grant is claimed. |
