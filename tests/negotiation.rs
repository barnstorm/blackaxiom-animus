//! BA-CAR-001 AN-07: negotiation and counterparty decisions, run through the kernel.
//!
//! A proposal and every answer to it is an actor's intent (`proposal.propose`, `proposal.counter`,
//! `proposal.accept`, `proposal.reject`) in the kernel's operation journal, which the kernel itself carries out in
//! its tick against the proposal ledger. What one party put reaches the other as an observation. The party whose
//! answer is awaited decides for itself, once it has perceived the terms: by the reference rule on its own
//! preferences (`offer.<term>.min`, `offer.<term>.max`), or by the decision point when one is installed. A
//! commitment that is a world action is confirmed by the world: the proposer's ordinary intent, and its outcome.
//!
//! Every test drives the kernel as a host does: intents in through `submit_intent` or the contract's `submit`,
//! `step`, intents out through `take_dispatched`, outcomes in through `apply_outcome`.

use animus::agency::ProposalStatus;
use animus::decision::{DecisionAnswer, DecisionRequest};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::{ActionIntent, ActionOutcome, AgentRecord, IntentStatus};
use animus::vocabulary::{event, negotiation};
use nexus::{Intent, Provider, Status, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

/// A seller who takes no less than `floor` and a buyer who pays no more than `ceiling`, both able to trade.
fn market(floor: i64, ceiling: i64) -> AnimusKernel {
    let mut k = AnimusKernel::new(KernelConfig::new("an07", 7));
    k.start().unwrap();
    let mut seller = AgentRecord::new("agent:seller", "trader");
    seller.capabilities.insert("trade".into());
    seller.preferences.insert("offer.price.min".into(), floor);
    let mut buyer = AgentRecord::new("agent:buyer", "trader");
    buyer.capabilities.insert("trade".into());
    buyer.preferences.insert("offer.price.max".into(), ceiling);
    k.create_agent(seller).unwrap();
    k.create_agent(buyer).unwrap();
    k.create_agent(AgentRecord::new("agent:bystander", "trader")).unwrap();
    k
}

fn terms(price: i64) -> Value {
    Value::map([("price", price.into()), ("quantity", 5.into()), ("item", "grain".into())])
}

/// An actor's message as its intent, the way a host or an actor's decision provider sends one.
fn message(k: &AnimusKernel, id: &str, agent: &str, action: &str, parameters: Value) -> ActionIntent {
    ActionIntent {
        intent_id: id.into(),
        agent_id: agent.into(),
        action_type: action.into(),
        parameters,
        requested_tick: k.tick(),
        deadline_tick: None,
        expected_revisions: BTreeMap::new(),
        idempotency_key: format!("an07/{id}"),
        execution_epoch: 1,
        status: IntentStatus::Proposed,
        executor_id: animus::DEFAULT_EXECUTOR.into(),
        progress: 0,
        reservations: Vec::new(),
    }
}

fn send(k: &mut AnimusKernel, id: &str, agent: &str, action: &str, parameters: Value) {
    let intent = message(k, id, agent, action, parameters);
    k.submit_intent(intent).unwrap();
}

/// The seller's opening offer at `price`, with whatever else the proposal names.
fn offer(k: &mut AnimusKernel, id: &str, price: i64, extra: &[(&str, Value)]) {
    let mut parameters = BTreeMap::from([(negotiation::COUNTERPARTY.to_string(), Value::from("agent:buyer")), (negotiation::TERMS.to_string(), terms(price))]);
    parameters.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
    send(k, id, "agent:seller", negotiation::PROPOSE, Value::Map(parameters));
}

fn answer(proposal: &str, revision: i64) -> Value {
    Value::map([(negotiation::PROPOSAL_ID, proposal.into()), (negotiation::REVISION, revision.into())])
}

fn status(k: &AnimusKernel, proposal: &str) -> ProposalStatus {
    k.negotiations.proposals[proposal].status
}

fn price(k: &AnimusKernel, proposal: &str) -> Option<i64> {
    k.negotiations.proposals[proposal].terms.get("price").and_then(Value::as_int)
}

/// The messages in the journal, in the order issued: (actor, action, status, reason of a refused one).
fn journal(k: &AnimusKernel) -> Vec<(String, String, IntentStatus)> {
    let mut all: Vec<&ActionIntent> = k.intents.values().filter(|i| negotiation::is_message(&i.action_type)).collect();
    all.sort_by_key(|i| (i.requested_tick, i.intent_id.strip_prefix("intent.").and_then(|n| n.parse::<u64>().ok()).unwrap_or(0)));
    all.iter().map(|i| (i.agent_id.clone(), i.action_type.clone(), i.status)).collect()
}

fn logged(k: &AnimusKernel, kind: &str) -> Vec<(String, String, String)> {
    k.filter_events(None, Some(kind)).iter().map(|e| (e.entity.clone(), e.correlation_id.clone(), e.reason_code.clone())).collect()
}

fn outcome(intent_id: &str, status: IntentStatus, reason: &str) -> ActionOutcome {
    ActionOutcome { intent_id: intent_id.into(), outcome_id: format!("outcome:{intent_id}"), status, completion_tick: 0, effects: Value::Null, event_refs: vec!["world:event:9".into()], reason_code: reason.into() }
}

fn did(agent: &str, action: &str) -> (String, String, IntentStatus) {
    (agent.to_string(), action.to_string(), IntentStatus::Committed)
}

/// AN-07.T1: "Two subjects with different preferences can propose, reject, revise and accept an offer."
#[test]
fn two_actors_with_different_preferences_propose_revise_accept_and_reject() {
    // The seller asks 100 and would take 60; the buyer pays no more than 80.
    let mut k = market(60, 80);
    offer(&mut k, "offer:1", 100, &[]);
    assert!(k.negotiations.proposals.is_empty(), "a message is carried out in the tick, not when it is sent");

    // Tick 1: the offer is in the ledger and on its way to the buyer.
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Proposed, Some(100)));
    assert_eq!(k.intents["offer:1"].status, IntentStatus::Committed, "the message intent is closed with its outcome");
    assert_eq!(k.beliefs["agent:buyer"].get("proposal.1", negotiation::OFFER), &Value::Unknown, "not perceived yet: the buyer has not answered");
    assert_eq!(journal(&k).len(), 1);

    // Tick 2: the buyer has perceived it. 100 is more than it pays: it revises the price to its own limit.
    step_once(&mut k);
    let perceived = k.beliefs["agent:buyer"].get("proposal.1", negotiation::OFFER).clone();
    assert_eq!(perceived.get("revision").and_then(Value::as_int), Some(1));
    assert_eq!(perceived.get("by").and_then(Value::as_str), Some("agent:seller"));
    assert_eq!(perceived.get("terms"), Some(&terms(100)));
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Countered, Some(80)));
    assert_eq!(k.negotiations.proposals["proposal.1"].terms, terms(80), "only the term it objects to changed");
    assert!(k.negotiations.commitments.is_empty());

    // Tick 3: the seller has perceived the revision. 80 is above its floor: it accepts, both have authorised the
    // same terms, and with no world action named the commitment is made.
    step_once(&mut k);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Committed);
    let commitments: Vec<&Value> = k.negotiations.commitments.values().collect();
    assert_eq!(commitments.len(), 1);
    assert_eq!(commitments[0].get("terms"), Some(&terms(80)));
    assert_eq!(commitments[0].get("proposer_id").and_then(Value::as_str), Some("agent:seller"));
    assert_eq!(commitments[0].get("counterparty_id").and_then(Value::as_str), Some("agent:buyer"));
    assert_eq!(
        journal(&k),
        vec![did("agent:seller", negotiation::PROPOSE), did("agent:buyer", negotiation::COUNTER), did("agent:seller", negotiation::ACCEPT)],
        "each answer is its actor's own intent, carried out and closed"
    );
    assert_eq!(logged(&k, event::PROPOSAL_PROPOSED).len(), 1);
    assert_eq!(logged(&k, event::PROPOSAL_COUNTERED), vec![("agent:seller".to_string(), "proposal.1".to_string(), "agent:buyer".to_string())]);
    assert_eq!(logged(&k, event::PROPOSAL_ACCEPTED).len(), 1);
    assert_eq!(logged(&k, event::PROPOSAL_COMMITTED).len(), 1);
    assert!(k.take_dispatched().is_empty(), "a message is the kernel's to carry out: no executor is handed one");
    step_once(&mut k);
    assert_eq!(journal(&k).len(), 3, "nothing more is said about a committed proposal");

    // Preferences that do not meet: the seller takes no less than 90, the buyer pays no more than 80, and the
    // proposal allows three revisions. Offer 100, revised to 80, revised to 90, rejected.
    let mut k = market(90, 80);
    offer(&mut k, "offer:1", 100, &[(negotiation::MAX_REVISIONS, 3.into())]);
    for _ in 0..4 {
        step_once(&mut k);
    }
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Rejected, Some(90)));
    assert_eq!(k.negotiations.proposals["proposal.1"].revision, 3);
    assert_eq!(
        journal(&k),
        vec![did("agent:seller", negotiation::PROPOSE), did("agent:buyer", negotiation::COUNTER), did("agent:seller", negotiation::COUNTER), did("agent:buyer", negotiation::REJECT)]
    );
    assert_eq!(logged(&k, event::PROPOSAL_REJECTED), vec![("agent:buyer".to_string(), "proposal.1".to_string(), "REVISIONS_EXHAUSTED".to_string())]);
    assert!(k.negotiations.commitments.is_empty());

    // An offer already within the other's limits is accepted as it stands.
    let mut k = market(60, 80);
    offer(&mut k, "offer:1", 70, &[]);
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Committed, Some(70)));
    assert_eq!(journal(&k), vec![did("agent:seller", negotiation::PROPOSE), did("agent:buyer", negotiation::ACCEPT)]);
}

/// "Keep each party's decision independent" (BA-CAR-001 AN-07, correction): a decision point is put each party's
/// answer separately, with the proposal and the answers in the reference order, and what it answers for one party
/// stands for that party alone.
#[test]
fn a_decision_point_answers_for_the_party_it_is_asked_about() {
    let mut k = market(60, 80);
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    k.set_decision_point(move |req: &DecisionRequest| {
        seen.borrow_mut().push(req.clone());
        match req {
            // The buyer would revise 100 down to 80 by the reference rule; the point has it take the offer.
            DecisionRequest::Proposal { agent_id, candidates, .. } if agent_id == "agent:buyer" => {
                DecisionAnswer::Choose(candidates.iter().position(|c| c.get("answer").and_then(Value::as_str) == Some(negotiation::ACCEPT)).unwrap())
            }
            other => other.default_answer(),
        }
    });
    offer(&mut k, "offer:1", 100, &[]);
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Committed, Some(100)));
    let asked: Vec<DecisionRequest> = log.borrow().iter().filter(|r| matches!(r, DecisionRequest::Proposal { .. })).cloned().collect();
    assert_eq!(asked.len(), 1, "the seller made the offer and is asked nothing about it");
    let DecisionRequest::Proposal { agent_id, tick, proposal, candidates } = &asked[0] else { unreachable!() };
    assert_eq!((agent_id.as_str(), *tick), ("agent:buyer", 2));
    assert_eq!(proposal.get("proposal_id").and_then(Value::as_str), Some("proposal.1"));
    assert_eq!(proposal.get("terms"), Some(&terms(100)));
    let answers: Vec<&str> = candidates.iter().filter_map(|c| c.get("answer").and_then(Value::as_str)).collect();
    assert_eq!(answers, vec![negotiation::COUNTER, negotiation::REJECT, negotiation::ACCEPT], "the reference answer first");
    assert_eq!(candidates[0].get("terms"), Some(&terms(80)));
    assert_eq!(asked[0].to_value().get("kind").and_then(Value::as_str), Some("proposal"));
    assert_eq!((asked[0].candidate_count(), asked[0].agent_id()), (3, "agent:buyer"));

    // A point that gives no answer leaves the proposal open: it is asked again on the next tick.
    let mut k = market(60, 80);
    let times = Rc::new(RefCell::new(0));
    let seen = times.clone();
    k.set_decision_point(move |req: &DecisionRequest| match req {
        DecisionRequest::Proposal { .. } => {
            *seen.borrow_mut() += 1;
            DecisionAnswer::Decline
        }
        other => other.default_answer(),
    });
    offer(&mut k, "offer:1", 100, &[]);
    for _ in 0..4 {
        step_once(&mut k);
    }
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Proposed);
    assert_eq!(*times.borrow(), 3, "ticks 2, 3 and 4");
}

/// AN-07.T2: "Rejection and expiry release applicable reservations. No commitment becomes effective without the
/// required authorization."
#[test]
fn rejection_and_expiry_release_reservations_and_nothing_commits_without_every_authorisation() {
    // --- Reservations. The proposal holds the one berth while it is open.
    let mut k = market(90, 80);
    k.resource_capacities.insert("dock.berth".into(), 1);
    let berth = [(negotiation::RESERVATIONS, Value::List(vec!["dock.berth".into()])), (negotiation::MAX_REVISIONS, 1.into())];
    offer(&mut k, "offer:1", 100, &berth);
    offer(&mut k, "offer:2", 100, &berth);
    step_once(&mut k);
    let held = k.reservations_on("dock.berth");
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].reservation.intent_id.as_str(), held[0].reservation.owner.as_str()), ("proposal.1", "agent:seller"));
    assert_eq!(k.negotiations.proposals["proposal.1"].reservation_refs, vec![held[0].reservation.reservation_id.clone()]);
    assert_eq!(k.intents["offer:2"].status, IntentStatus::Rejected, "the second offer cannot have the berth: refused, with no proposal");
    assert_eq!(k.negotiations.proposals.len(), 1);
    // Rejection releases it (one revision allowed, and 100 is too much for the buyer).
    step_once(&mut k);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Rejected);
    assert!(k.reservations_on("dock.berth").is_empty(), "rejection releases the reservation");
    assert!(k.negotiations.proposals["proposal.1"].reservation_refs.is_empty());

    // Expiry releases it: nobody answers (the buyer's decision point stays silent) and the offer lapses at tick 3.
    let mut k = market(60, 80);
    k.resource_capacities.insert("dock.berth".into(), 1);
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
        other => other.default_answer(),
    });
    offer(&mut k, "offer:1", 100, &[(negotiation::RESERVATIONS, Value::List(vec!["dock.berth".into()])), (negotiation::EXPIRES_TICK, 3.into())]);
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), k.reservations_on("dock.berth").len()), (ProposalStatus::Proposed, 1));
    step_once(&mut k);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Expired);
    assert!(k.reservations_on("dock.berth").is_empty(), "expiry releases the reservation");
    assert_eq!(logged(&k, event::PROPOSAL_EXPIRED).len(), 1);
    // An acceptance that arrives after the expiry commits nothing.
    send(&mut k, "late:1", "agent:buyer", negotiation::ACCEPT, answer("proposal.1", 1));
    step_once(&mut k);
    assert_eq!(k.intents["late:1"].status, IntentStatus::Rejected);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Expired);
    assert!(k.negotiations.commitments.is_empty());

    // --- Authorisation. One party's word is no commitment; a stranger's is no word; a party without the
    // capability the proposal requires cannot give its own.
    let mut k = market(60, 200);
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
        other => other.default_answer(),
    });
    offer(&mut k, "offer:1", 100, &[(negotiation::CAPABILITIES, Value::List(vec!["licensed".into()]))]);
    step_once(&mut k);
    assert!(k.negotiations.proposals.is_empty(), "the seller is not licensed: it cannot propose what it could not authorise");
    assert_eq!(k.intents["offer:1"].status, IntentStatus::Rejected);
    k.agents.get_mut("agent:seller").unwrap().capabilities.insert("licensed".into());
    offer(&mut k, "offer:2", 100, &[(negotiation::CAPABILITIES, Value::List(vec!["licensed".into()]))]);
    step_once(&mut k);
    let p = k.negotiations.proposals["proposal.1"].clone();
    assert_eq!((p.proposer_authorized, p.counterparty_authorized, p.status), (true, false, ProposalStatus::Proposed));
    send(&mut k, "stranger:1", "agent:bystander", negotiation::ACCEPT, answer("proposal.1", 1));
    send(&mut k, "unlicensed:1", "agent:buyer", negotiation::ACCEPT, answer("proposal.1", 1));
    step_once(&mut k);
    assert_eq!((k.intents["stranger:1"].status, k.intents["unlicensed:1"].status), (IntentStatus::Rejected, IntentStatus::Rejected));
    assert_eq!(logged(&k, event::PROPOSAL_ACCEPTED).len(), 0);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Proposed);
    assert!(k.negotiations.commitments.is_empty(), "no commitment without the counterparty's authorisation");
    // Left to itself, the unlicensed buyer's own answer is to reject.
    k.take_decision_point();
    step_once(&mut k);
    assert_eq!(logged(&k, event::PROPOSAL_REJECTED), vec![("agent:buyer".to_string(), "proposal.1".to_string(), "CAPABILITY".to_string())]);

    // --- The world's confirmation ("Validate all final commitments through the authoritative provider"). A
    // proposal that names the world action its commitment is: both parties authorise, and the commitment waits
    // on the outcome of that action, which is the proposer's ordinary intent.
    for confirmed in [false, true] {
        let mut k = market(60, 80);
        k.resource_capacities.insert("dock.berth".into(), 1);
        offer(&mut k, "offer:1", 70, &[(negotiation::COMMIT_ACTION, "trade.execute".into()), (negotiation::RESERVATIONS, Value::List(vec!["dock.berth".into()]))]);
        step_once(&mut k);
        step_once(&mut k);
        assert_eq!(status(&k, "proposal.1"), ProposalStatus::Accepted, "both have authorised");
        assert!(k.negotiations.commitments.is_empty(), "and the commitment is not effective until the world confirms");
        assert_eq!(k.reservations_on("dock.berth").len(), 1, "what it reserved is still held");
        let to_world = k.take_dispatched();
        assert_eq!(to_world.len(), 1);
        assert_eq!((to_world[0].agent_id.as_str(), to_world[0].action_type.as_str()), ("agent:seller", "trade.execute"));
        assert_eq!(to_world[0].parameters.get(negotiation::PROPOSAL_ID).and_then(Value::as_str), Some("proposal.1"));
        assert_eq!(to_world[0].parameters.get(negotiation::COUNTERPARTY).and_then(Value::as_str), Some("agent:buyer"));
        assert_eq!(to_world[0].parameters.get(negotiation::TERMS), Some(&terms(70)));
        assert_eq!(k.negotiations.proposals["proposal.1"].commit_intent_id.as_deref(), Some(to_world[0].intent_id.as_str()));
        step_once(&mut k);
        assert!(k.negotiations.commitments.is_empty() && k.take_dispatched().is_empty(), "it waits, and asks once");
        if confirmed {
            assert!(k.apply_outcome(outcome(&to_world[0].intent_id, IntentStatus::Committed, "OK")).unwrap());
            assert_eq!(status(&k, "proposal.1"), ProposalStatus::Committed);
            let commitment = k.negotiations.commitments.values().next().unwrap();
            assert_eq!(commitment.get("intent_id").and_then(Value::as_str), Some(to_world[0].intent_id.as_str()));
            assert_eq!(commitment.get("event_refs"), Some(&Value::List(vec!["world:event:9".into()])), "the commitment cites what the world committed");
        } else {
            assert!(k.apply_outcome(outcome(&to_world[0].intent_id, IntentStatus::Failed, "INSUFFICIENT_STOCK")).unwrap());
            assert_eq!(status(&k, "proposal.1"), ProposalStatus::Rejected);
            assert!(k.negotiations.commitments.is_empty(), "the world refused: there is no commitment");
            assert_eq!(logged(&k, event::PROPOSAL_REJECTED), vec![("agent:seller".to_string(), "proposal.1".to_string(), "INSUFFICIENT_STOCK".to_string())]);
        }
        assert!(k.reservations_on("dock.berth").is_empty(), "either way the reservation is released");
    }
}

/// AN-07.T3, first half: "Duplicate or delayed messages do not produce duplicate commitments."
#[test]
fn duplicate_and_delayed_messages_make_no_second_proposal_and_no_second_commitment() {
    let mut k = market(60, 80);
    k.set_decision_point(|req: &DecisionRequest| match req {
        DecisionRequest::Proposal { .. } => DecisionAnswer::Decline,
        other => other.default_answer(),
    });
    // The same offer sent twice under one id, and once more under another id with the same idempotency key.
    offer(&mut k, "offer:1", 100, &[]);
    offer(&mut k, "offer:1", 100, &[]);
    let mut again = message(&k, "offer:1:retry", "agent:seller", negotiation::PROPOSE, Value::map([(negotiation::COUNTERPARTY, "agent:buyer".into()), (negotiation::TERMS, terms(100))]));
    again.idempotency_key = "an07/offer:1".into();
    k.submit_intent(again).unwrap();
    step_once(&mut k);
    assert_eq!(k.negotiations.proposals.len(), 1, "one offer, however often it arrived");
    assert_eq!(logged(&k, event::PROPOSAL_PROPOSED).len(), 1);
    assert_eq!(k.intents["offer:1:retry"].status, IntentStatus::Committed, "the retry is answered, with the proposal the first made");
    step_once(&mut k);

    // The buyer revises to 80. Then a delayed acceptance of revision 1 arrives from the seller's side of the old
    // terms, and a delayed acceptance of revision 1 from the buyer: neither authorises revision 2.
    send(&mut k, "buyer:counter", "agent:buyer", negotiation::COUNTER, Value::map([(negotiation::PROPOSAL_ID, "proposal.1".into()), (negotiation::REVISION, 1.into()), (negotiation::TERMS, terms(80))]));
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Countered, Some(80)));
    send(&mut k, "seller:stale", "agent:seller", negotiation::ACCEPT, answer("proposal.1", 1));
    step_once(&mut k);
    assert_eq!(k.intents["seller:stale"].status, IntentStatus::Rejected, "an answer to terms that are no longer on the table");
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Countered);
    assert!(k.negotiations.commitments.is_empty());

    // The seller accepts revision 2, twice (the same message, and a retry under a new id), and the buyer's own
    // counter arrives again.
    send(&mut k, "seller:accept", "agent:seller", negotiation::ACCEPT, answer("proposal.1", 2));
    let mut retry = message(&k, "seller:accept:retry", "agent:seller", negotiation::ACCEPT, answer("proposal.1", 2));
    retry.idempotency_key = "an07/seller:accept".into();
    k.submit_intent(retry).unwrap();
    step_once(&mut k);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Committed);
    assert_eq!(k.negotiations.commitments.len(), 1);
    send(&mut k, "buyer:counter:late", "agent:buyer", negotiation::COUNTER, Value::map([(negotiation::PROPOSAL_ID, "proposal.1".into()), (negotiation::REVISION, 2.into()), (negotiation::TERMS, terms(10))]));
    send(&mut k, "seller:accept:late", "agent:seller", negotiation::ACCEPT, answer("proposal.1", 2));
    send(&mut k, "buyer:reject:late", "agent:buyer", negotiation::REJECT, answer("proposal.1", 2));
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Committed, Some(80)), "a committed proposal is not reopened");
    assert_eq!(k.negotiations.commitments.len(), 1, "and there is one commitment");
    assert_eq!(logged(&k, event::PROPOSAL_COMMITTED).len(), 1);
    for late in ["buyer:counter:late", "seller:accept:late", "buyer:reject:late"] {
        assert_eq!(k.intents[late].status, IntentStatus::Rejected, "{late}");
    }

    // The world's confirmation delivered twice makes one commitment.
    let mut k = market(60, 80);
    offer(&mut k, "offer:1", 70, &[(negotiation::COMMIT_ACTION, "trade.execute".into())]);
    step_once(&mut k);
    step_once(&mut k);
    let to_world = k.take_dispatched();
    assert!(k.apply_outcome(outcome(&to_world[0].intent_id, IntentStatus::Committed, "OK")).unwrap());
    assert!(!k.apply_outcome(outcome(&to_world[0].intent_id, IntentStatus::Committed, "OK")).unwrap());
    assert_eq!(k.negotiations.commitments.len(), 1);
}

/// The same messages through the NEXUS provider contract (the way a composition or another process sends them):
/// the operation id is the message's identity, and a replayed submission is answered from its receipt.
#[test]
fn a_proposal_submitted_through_the_contract_is_carried_out_the_same_way() {
    let mut k = market(60, 80);
    let intent = Intent {
        operation_id: "op:offer:1".into(),
        issuer_id: "host".into(),
        actor_ref: Some("agent:seller".into()),
        action_type: negotiation::PROPOSE.into(),
        schema_version: 1,
        effective_tick: None,
        expected_revisions: Default::default(),
        execution_epoch: Some(1),
        parameters: Value::map([(negotiation::COUNTERPARTY, "agent:buyer".into()), (negotiation::TERMS, terms(70))]),
    };
    let first = Provider::submit(&mut k, &intent).unwrap();
    assert_eq!(first.status, Status::Accepted);
    assert_eq!(Provider::submit(&mut k, &intent).unwrap(), first, "a replay is answered from the receipt");
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!(k.negotiations.proposals.len(), 1);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Committed, Some(70)));
    assert_eq!(k.negotiations.commitments.len(), 1);
}

/// AN-07.T3, second half: "The exchange survives checkpoint and restore." A kernel restored in the middle of an
/// exchange (an offer revised and not yet answered, its reservation held), and again while the commitment waits on
/// the world, goes on exactly as the one that was never interrupted.
#[test]
fn a_restored_kernel_goes_on_with_the_exchange_as_the_uninterrupted_one_does() {
    let mut k = market(60, 80);
    k.resource_capacities.insert("dock.berth".into(), 1);
    offer(&mut k, "offer:1", 100, &[(negotiation::COMMIT_ACTION, "trade.execute".into()), (negotiation::RESERVATIONS, Value::List(vec!["dock.berth".into()]))]);
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Countered, Some(80)));

    let restore = |from: &AnimusKernel| {
        let mut r = AnimusKernel::new(KernelConfig::new("an07", 7));
        r.start().unwrap();
        r.restore_snapshot(&from.export_snapshot()).unwrap();
        assert_eq!(r.state_hash(), from.state_hash());
        assert_eq!(r.negotiations, from.negotiations, "the ledger: proposals, message keys, commitments");
        assert_eq!(r.active_reservations, from.active_reservations);
        r
    };
    let mut r = restore(&k);
    assert_eq!(r.reservations_on("dock.berth").len(), 1);

    // Both go on: the seller accepts the revision, and the world is asked once in each.
    step_once(&mut k);
    step_once(&mut r);
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(status(&r, "proposal.1"), ProposalStatus::Accepted);
    let (a, b) = (k.take_dispatched(), r.take_dispatched());
    assert_eq!(a, b);
    assert_eq!(a.len(), 1);

    // Saved again while the commitment waits on the world; the outcome reaches the third kernel as well.
    let mut r2 = restore(&r);
    assert!(r2.take_dispatched().is_empty(), "the intent the world holds is not handed out twice");
    for kernel in [&mut k, &mut r, &mut r2] {
        assert!(kernel.apply_outcome(outcome(&a[0].intent_id, IntentStatus::Committed, "OK")).unwrap());
        step_once(kernel);
        assert_eq!(status(kernel, "proposal.1"), ProposalStatus::Committed);
        assert_eq!(kernel.negotiations.commitments.len(), 1);
        assert!(kernel.reservations_on("dock.berth").is_empty());
    }
    assert_eq!(r.state_hash(), k.state_hash());
    assert_eq!(r2.state_hash(), k.state_hash());
    assert_eq!(r2.negotiations, k.negotiations);

    // A message replayed to the restored kernel is still a duplicate there.
    offer(&mut r2, "offer:1", 100, &[(negotiation::COMMIT_ACTION, "trade.execute".into()), (negotiation::RESERVATIONS, Value::List(vec!["dock.berth".into()]))]);
    step_once(&mut r2);
    assert_eq!(r2.negotiations.proposals.len(), 1);
    assert_eq!(r2.negotiations.commitments.len(), 1);
}

/// AN-07.T1, the opening offer: "Two subjects with different preferences can propose". The seller's own goal (a stall
/// on offer) is reached by an action `proposal.propose` bound to a buyer it believes in; it plans it and sends it as a
/// step of its own plan, and the terms are the ones it prefers to open with (`offer.price.open`), not a host's. The
/// buyer revises to its limit, the seller accepts, and the commitment is made. The step closes the seller's plan, and
/// once the market reports the stall on offer it makes no second one.
#[test]
fn an_actor_opens_an_offer_from_its_own_plan_and_its_preferences() {
    let mut k = AnimusKernel::new(KernelConfig::new("an07-open", 7));
    k.start().unwrap();
    let mut seller = AgentRecord::new("agent:seller", "trader");
    seller.preferences.insert("offer.price.open".into(), 90);
    seller.preferences.insert("offer.price.min".into(), 60);
    let mut buyer = AgentRecord::new("agent:buyer", "trader");
    buyer.preferences.insert("offer.price.max".into(), 70);
    k.create_agent(seller).unwrap();
    k.create_agent(buyer).unwrap();
    k.goals.push(animus::motivation::GoalDef {
        id: "goal:sell".into(),
        priority_class: 1,
        urgency: 100,
        preference: 0,
        obligation: 0,
        expected_benefit: 100,
        estimated_cost: 0,
        risk: 0,
        desired_state: animus::GoapState::from([("stall.offered".into(), true.into())]),
        min_commitment_ticks: 0,
        interruptible: true,
        need_trigger: None,
        eligibility: animus::GoapState::new(),
        terms: vec![],
    });
    k.profiles.insert("trader".into(), animus::motivation::ArchetypeProfile { id: "trader".into(), goals: vec!["goal:none".into()], actions: vec![] });
    k.profile_overrides.insert("agent:seller".into(), "seller".into());
    k.profiles.insert("seller".into(), animus::motivation::ArchetypeProfile { id: "seller".into(), goals: vec!["goal:sell".into()], actions: vec![negotiation::PROPOSE.into()] });
    k.actions.push(animus::motivation::AgentActionDef {
        id: negotiation::PROPOSE.into(),
        preconditions: animus::GoapState::new(),
        predicted_effects: animus::GoapState::from([("stall.offered".into(), true.into())]),
        cost: 1,
        duration_ticks: 1,
        required_capabilities: Default::default(),
        required_reservations: vec![],
        interruptible: true,
        parameters: vec![animus::motivation::ActionParam { name: negotiation::COUNTERPARTY.into(), believed: "buys".into(), equals: Some(true.into()), rank_by: None, also: vec![] }],
    });
    k.push_observation(animus::beliefs::Observation { recipient: "agent:seller".into(), subject: "agent:buyer".into(), predicate: "buys".into(), value: true.into(), tick: 0, source: "market".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    step_once(&mut k);
    assert_eq!(journal(&k), vec![("agent:seller".to_string(), negotiation::PROPOSE.to_string(), IntentStatus::Dispatched)], "the seller sent its offer");
    // The market says the stall is on offer, as a world reports the effect of an action.
    k.push_observation(animus::beliefs::Observation { recipient: "agent:seller".into(), subject: "stall".into(), predicate: "offered".into(), value: true.into(), tick: 1, source: "market".into(), confidence: 1000, expiry_tick: None, evidence: Value::Null }).unwrap();
    for _ in 0..5 {
        step_once(&mut k);
    }
    assert_eq!(k.negotiations.proposals.len(), 1, "one offer");
    let p = &k.negotiations.proposals["proposal.1"];
    assert_eq!((p.proposer_id.as_str(), p.counterparty_id.as_str()), ("agent:seller", "agent:buyer"));
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Committed, Some(70)));
    assert_eq!(journal(&k), vec![did("agent:seller", negotiation::PROPOSE), did("agent:buyer", negotiation::COUNTER), did("agent:seller", negotiation::ACCEPT)]);
    let opened = k.intents.values().find(|i| i.action_type == negotiation::PROPOSE).unwrap();
    assert_eq!(opened.parameters, Value::map([(negotiation::COUNTERPARTY, "agent:buyer".into())]), "the seller's own step, bound to the buyer it believes in");
    assert_eq!(logged(&k, event::PROPOSAL_PROPOSED).len(), 1);
}

/// AN-07.T2: "No commitment becomes effective without the required authorization." With a world, the world is the
/// authority for a commitment: a proposal both parties accept that names no world action to confirm it is rejected
/// (UNVALIDATED) and nothing is committed; alone, the kernel's ledger is the record.
#[test]
fn with_a_world_a_commitment_needs_the_worlds_action() {
    let mut k = market(60, 80);
    k.register_provider(Box::new(animus::world_provider::ReferenceGraphWorld::new("world"))).unwrap();
    offer(&mut k, "offer:1", 70, &[]);
    for _ in 0..3 {
        step_once(&mut k);
    }
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Rejected);
    assert!(k.negotiations.commitments.is_empty(), "nothing commits that the world did not confirm");
    assert_eq!(logged(&k, event::PROPOSAL_REJECTED), vec![("agent:seller".to_string(), "proposal.1".to_string(), "UNVALIDATED".to_string())]);
}

/// BA-CAR-001 SYS-06 and spec 12.1: a party at the aggregate profile does not answer an offer for itself. The buyer is
/// contracted into a cohort before it perceives the seller's offer: it perceives it and does not answer, so the offer
/// stays as proposed; expanded again, it answers at its next decision as it would have.
#[test]
fn an_aggregate_party_answers_no_offer_until_it_is_individual_again() {
    use animus::fidelity::AggregationPolicy;
    let mut k = market(60, 80);
    offer(&mut k, "offer:1", 100, &[]);
    step_once(&mut k);
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Proposed);
    let holdings = BTreeMap::from([("agent:buyer".to_string(), BTreeMap::from([("coin".to_string(), 80)]))]);
    k.contract_cohort("cohort:buyers", &holdings, AggregationPolicy::ExactPreservation, Default::default(), "executor:herd").unwrap();
    step_once(&mut k);
    step_once(&mut k);
    assert_eq!(k.beliefs["agent:buyer"].get("proposal.1", negotiation::OFFER).get("revision").and_then(Value::as_int), Some(1), "the buyer perceives the offer");
    assert_eq!(status(&k, "proposal.1"), ProposalStatus::Proposed, "and does not answer it while aggregate");
    assert_eq!(journal(&k).len(), 1, "only the seller's message");
    k.expand_cohort("cohort:buyers", 0, animus::DEFAULT_EXECUTOR).unwrap();
    step_once(&mut k);
    assert_eq!((status(&k, "proposal.1"), price(&k, "proposal.1")), (ProposalStatus::Countered, Some(80)), "individual again, it revises the price to its limit");
}
