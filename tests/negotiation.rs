//! BA-CAR-001 AN-07: Negotiation and counterparty proposals (generic proposal lifecycle).

use animus::agency::{ProposalRecord, ProposalStatus};
use animus::kernel::{AnimusKernel, KernelConfig};
use animus::types::AgentRecord;
use nexus::{ErrorCode, Value};
use std::collections::BTreeSet;

fn step_once(k: &mut AnimusKernel) {
    let next = k.tick() + 1;
    k.step(next, 100).unwrap();
}

fn make_party(id: &str, pref_name: &str, pref_val: i64, caps: &[&str]) -> AgentRecord {
    let mut a = AgentRecord::new(id, "subject");
    a.preferences.insert(pref_name.into(), pref_val);
    for c in caps {
        a.capabilities.insert((*c).into());
    }
    a
}

#[test]
fn two_subjects_with_different_preferences_propose_reject_revise_and_accept() {
    let mut k = AnimusKernel::new(KernelConfig::new("an07-t1", 11));
    k.start().unwrap();
    // Two independent subjects with different threshold preferences.
    k.create_agent(make_party("agent:buyer", "max_price", 12, &["negotiate"])).unwrap();
    k.create_agent(make_party("agent:seller", "min_price", 10, &["negotiate"])).unwrap();

    // Buyer proposes price 8 (< seller's min_price 10).
    let mut prop = ProposalRecord::new(
        "prop.1",
        "agent:buyer",
        "agent:seller",
        Value::map([("item", "timber".into()), ("price", 8.into())]),
        0,
        "msg:prop.1:v1",
    );
    prop.required_capabilities = BTreeSet::from(["negotiate".into()]);
    k.propose_offer(prop).unwrap();
    assert_eq!(k.negotiations.proposals["prop.1"].status, ProposalStatus::Proposed);

    // Seller evaluates independently against its own preference (min_price 10) and counters with 11.
    let offered_price = k.negotiations.proposals["prop.1"].terms.get("price").and_then(Value::as_int).unwrap();
    let seller_min = k.agents["agent:seller"].preferences["min_price"];
    assert!(offered_price < seller_min);
    k.counter_offer(
        "prop.1",
        "agent:seller",
        Value::map([("item", "timber".into()), ("price", 11.into())]),
        "msg:prop.1:counter1",
        None,
    )
    .unwrap();
    assert_eq!(k.negotiations.proposals["prop.1"].status, ProposalStatus::Countered);
    assert_eq!(k.negotiations.proposals["prop.1"].revision, 2);

    // Buyer evaluates revised price 11 against max_price 12 -> accepts!
    let revised_price = k.negotiations.proposals["prop.1"].terms.get("price").and_then(Value::as_int).unwrap();
    let buyer_max = k.agents["agent:buyer"].preferences["max_price"];
    assert!(revised_price <= buyer_max);
    k.accept_offer("prop.1", "agent:buyer", "msg:prop.1:accept1").unwrap();
    assert_eq!(k.negotiations.proposals["prop.1"].status, ProposalStatus::Accepted);

    let commit_id = k.commit_offer("prop.1", "msg:prop.1:commit1").unwrap().expect("commitment created");
    assert_eq!(k.negotiations.proposals["prop.1"].status, ProposalStatus::Committed);
    assert!(k.negotiations.commitments.contains_key(&commit_id));

    // Also verify a separate proposal can be outright rejected.
    let prop2 = ProposalRecord::new(
        "prop.2",
        "agent:buyer",
        "agent:seller",
        Value::map([("item", "timber".into()), ("price", 1.into())]),
        0,
        "msg:prop.2:v1",
    );
    k.propose_offer(prop2).unwrap();
    k.reject_offer("prop.2", "agent:seller", "msg:prop.2:rej1", "TOO_LOW").unwrap();
    assert_eq!(k.negotiations.proposals["prop.2"].status, ProposalStatus::Rejected);
}

#[test]
fn rejection_and_expiry_release_reservations_and_require_authorization() {
    let mut k = AnimusKernel::new(KernelConfig::new("an07-t2", 12));
    k.start().unwrap();
    k.create_agent(make_party("agent:a", "p", 5, &["trade_auth"])).unwrap();
    k.create_agent(make_party("agent:b", "p", 5, &[])).unwrap(); // lacks "trade_auth"
    k.create_agent(make_party("agent:c", "p", 5, &["trade_auth"])).unwrap();

    // Shared resource with capacity 1.
    k.resource_capacities.insert("dock.berth".into(), 1);

    // Proposal 1 reserves dock.berth; rejection must release it.
    let mut p1 = ProposalRecord::new("prop.rej", "agent:a", "agent:c", Value::map([("slot", 1.into())]), 0, "k:rej:1");
    p1.required_reservations = vec!["dock.berth".into()];
    k.propose_offer(p1).unwrap();
    assert_eq!(k.active_reservations.get("dock.berth").map(Vec::len), Some(1));

    // A competing proposal for dock.berth is refused while p1 holds it.
    let mut p_block = ProposalRecord::new("prop.block", "agent:c", "agent:a", Value::map([("slot", 2.into())]), 0, "k:blk:1");
    p_block.required_reservations = vec!["dock.berth".into()];
    assert_eq!(k.propose_offer(p_block).unwrap_err().code, ErrorCode::WorkLimitReached);

    // Rejecting p1 releases dock.berth.
    k.reject_offer("prop.rej", "agent:c", "k:rej:2", "DECLINED").unwrap();
    assert!(k.active_reservations.get("dock.berth").is_none(), "rejection releases reservations");

    // Proposal 2 reserves dock.berth with expires_tick = 2; expiry releases it.
    let mut p2 = ProposalRecord::new("prop.exp", "agent:a", "agent:c", Value::map([("slot", 3.into())]), 0, "k:exp:1");
    p2.required_reservations = vec!["dock.berth".into()];
    p2.expires_tick = Some(2);
    k.propose_offer(p2).unwrap();
    assert_eq!(k.active_reservations.get("dock.berth").map(Vec::len), Some(1));

    step_once(&mut k); // tick 1
    assert_eq!(k.negotiations.proposals["prop.exp"].status, ProposalStatus::Proposed);
    step_once(&mut k); // tick 2 -> expires!
    assert_eq!(k.negotiations.proposals["prop.exp"].status, ProposalStatus::Expired);
    assert!(k.active_reservations.get("dock.berth").is_none(), "expiry releases reservations");

    // Authorization check: agent:b lacks "trade_auth"; cannot accept or commit without required authorization.
    let mut p3 = ProposalRecord::new("prop.auth", "agent:a", "agent:b", Value::map([("scope", "dock".into())]), 2, "k:auth:1");
    p3.required_capabilities = BTreeSet::from(["trade_auth".into()]);
    k.propose_offer(p3).unwrap();

    // Cannot commit before counterparty accepts.
    assert_eq!(k.commit_offer("prop.auth", "k:auth:early").unwrap_err().code, ErrorCode::NotAuthorised);
    // Counterparty without required capability is refused on accept.
    assert_eq!(k.accept_offer("prop.auth", "agent:b", "k:auth:acc").unwrap_err().code, ErrorCode::NotAuthorised);
    assert!(k.negotiations.commitments.is_empty(), "no commitment becomes effective without required authorization");
}

#[test]
fn duplicate_and_delayed_messages_are_idempotent_and_survive_restore() {
    let mut k = AnimusKernel::new(KernelConfig::new("an07-t3", 13));
    k.start().unwrap();
    k.create_agent(make_party("agent:a", "p", 5, &["ok"])).unwrap();
    k.create_agent(make_party("agent:b", "p", 5, &["ok"])).unwrap();

    let mut p = ProposalRecord::new("prop.idem", "agent:a", "agent:b", Value::map([("qty", 5.into())]), 0, "msg:prop:1");
    p.expires_tick = Some(10);
    k.propose_offer(p.clone()).unwrap();
    // Duplicate propose with the same idempotency key does not create a second proposal.
    k.propose_offer(p).unwrap();
    assert_eq!(k.negotiations.proposals.len(), 1);

    // Checkpoint & restore mid-negotiation preserves active proposal and idempotency keys.
    let snap = k.export_snapshot();
    let before_hash = k.state_hash();
    let mut restored = AnimusKernel::new(KernelConfig::new("an07-t3", 13));
    restored.restore_snapshot(&snap).unwrap();
    assert_eq!(restored.state_hash(), before_hash);
    assert_eq!(restored.negotiations.proposals["prop.idem"].status, ProposalStatus::Proposed);

    // Accept and commit on restored kernel.
    assert!(restored.accept_offer("prop.idem", "agent:b", "msg:acc:1").unwrap());
    // Duplicate accept message is a no-op.
    assert!(!restored.accept_offer("prop.idem", "agent:b", "msg:acc:1").unwrap());

    let c1 = restored.commit_offer("prop.idem", "msg:com:1").unwrap().expect("first commit succeeds");
    // Duplicate commit message (same or different key) never creates a duplicate commitment.
    let c2 = restored.commit_offer("prop.idem", "msg:com:1").unwrap().expect("idempotent commit returns original id");
    let c3 = restored.commit_offer("prop.idem", "msg:com:2").unwrap().expect("repeated commit returns original id");
    assert_eq!(c1, c2);
    assert_eq!(c1, c3);
    assert_eq!(restored.negotiations.commitments.len(), 1, "no duplicate commitments created");

    // Delayed accept message arriving after expiry is rejected and creates no commitment.
    let mut delayed = ProposalRecord::new("prop.delayed", "agent:a", "agent:b", Value::map([("qty", 1.into())]), 0, "msg:del:1");
    delayed.expires_tick = Some(1);
    restored.propose_offer(delayed).unwrap();
    restored.start().unwrap();
    step_once(&mut restored); // tick 1 -> expires
    assert_eq!(restored.negotiations.proposals["prop.delayed"].status, ProposalStatus::Expired);
    assert!(restored.accept_offer("prop.delayed", "agent:b", "msg:del:late_acc").is_err());
    assert_eq!(restored.negotiations.commitments.len(), 1, "delayed message after expiry produces no commitment");
}
