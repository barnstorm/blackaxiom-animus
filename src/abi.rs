//! Native C ABI implementing `include/animus_sdk.h` (spec 16, V-020).
//! Panics never cross the boundary; buffers are allocated by the library and freed with `al_buffer_free`.

use crate::beliefs::Observation;
use crate::kernel::{AnimusKernel, KernelConfig};
use crate::types::{ActionOutcome, AgentRecord};
use crate::vocabulary::message;
use nexus::{json, ErrorCode, NexusError, Result, Value};
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const AL_ABI_VERSION: u32 = 1;
pub const AL_OK: i32 = 0;
pub const AL_EMPTY: i32 = 1;
pub const AL_PENDING: i32 = 2;
pub const AL_INVALID_ARGUMENT: i32 = 3;
pub const AL_INVALID_STATE: i32 = 4;
pub const AL_UNSUPPORTED: i32 = 5;
pub const AL_CONFLICT: i32 = 6;
pub const AL_NOT_FOUND: i32 = 7;
pub const AL_BUDGET_EXHAUSTED: i32 = 8;
pub const AL_BACKPRESSURE: i32 = 9;
pub const AL_INTERNAL_ERROR: i32 = 99;

pub type AlStatus = i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AlView {
    pub data: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AlBuffer {
    pub data: *mut u8,
    pub len: usize,
}

impl AlBuffer {
    fn empty() -> AlBuffer {
        AlBuffer { data: std::ptr::null_mut(), len: 0 }
    }

    fn from_string(s: String) -> AlBuffer {
        let mut b = s.into_bytes().into_boxed_slice();
        let len = b.len();
        let data = b.as_mut_ptr();
        std::mem::forget(b);
        AlBuffer { data, len }
    }
}

pub struct AlInstance {
    pub kernel: AnimusKernel,
    pub outbox: VecDeque<String>,
}

unsafe fn view_bytes<'a>(v: AlView) -> std::result::Result<&'a [u8], AlStatus> {
    if v.data.is_null() && v.len != 0 {
        return Err(AL_INVALID_ARGUMENT);
    }
    Ok(if v.len == 0 { &[] } else { std::slice::from_raw_parts(v.data, v.len) })
}

fn err_status(e: &NexusError) -> AlStatus {
    match e.code {
        ErrorCode::InvalidSchema => AL_INVALID_ARGUMENT,
        ErrorCode::InvalidTransition => AL_INVALID_STATE,
        // A snapshot of a schema version this library does not read is refused as unsupported, not as an internal
        // failure (spec 16: "Reject incompatible major versions"; spec 17: "Reject incompatible state without changing
        // the source snapshot"). ORACLE's ABI answers the same code with DEC_UNSUPPORTED.
        ErrorCode::Unsupported | ErrorCode::MissingCapability | ErrorCode::IncompatibleVersion => AL_UNSUPPORTED,
        // A report from an executor that does not hold the actor's lease conflicts with the one that does (spec
        // 12.2: "Reject stale executor commands with an old epoch").
        ErrorCode::DuplicateConflict | ErrorCode::RevisionConflict | ErrorCode::NotAuthorised => AL_CONFLICT,
        ErrorCode::UnknownReference => AL_NOT_FOUND,
        ErrorCode::WorkLimitReached => AL_BUDGET_EXHAUSTED,
        _ => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub extern "C" fn al_abi_version() -> u32 {
    AL_ABI_VERSION
}

#[no_mangle]
pub unsafe extern "C" fn al_create(config: AlView, out: *mut *mut AlInstance) -> AlStatus {
    if out.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    *out = std::ptr::null_mut();
    let bytes = match view_bytes(config) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<AlInstance> {
        let v = if bytes.is_empty() { Value::map([]) } else { json::parse_bytes(bytes)? };
        let id = v.get("id").and_then(Value::as_str).unwrap_or("animus:1");
        let seed = v.get("seed").and_then(Value::as_int).unwrap_or(1) as u64;
        let cfg = KernelConfig::new(id, seed);
        Ok(AlInstance { kernel: AnimusKernel::new(cfg), outbox: VecDeque::new() })
    })) {
        Ok(Ok(inst)) => {
            *out = Box::into_raw(Box::new(inst));
            AL_OK
        }
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_register_provider(i: *mut AlInstance, descriptor: AlView) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    let bytes = match view_bytes(descriptor) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        let v = json::parse_bytes(bytes)?;
        let id = nexus::message::req_str(&v, "id")?;
        let scopes: Vec<String> = v
            .get("authority_scopes")
            .and_then(Value::as_list)
            .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        (*i).kernel.register_authorities(&scopes, &id)?;
        Ok(())
    })) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_register_executor(i: *mut AlInstance, descriptor: AlView) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    let bytes = match view_bytes(descriptor) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        let v = json::parse_bytes(bytes)?;
        let id = nexus::message::req_str(&v, "id")?;
        (*i).kernel.register_executor(&id);
        Ok(())
    })) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_start(i: *mut AlInstance) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| (*i).kernel.start())) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_step(i: *mut AlInstance, target_tick: i64, work_budget: u32) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        (*i).kernel.step(target_tick, work_budget as usize)?;
        // What the step dispatched leaves as executor intents (spec 16: "`al_poll` returns outbound provider
        // queries, commands, executor intents, and notifications"), each handed out once.
        for intent in (*i).kernel.take_dispatched() {
            let mut m = intent.to_value();
            if let Value::Map(fields) = &mut m {
                fields.insert(message::TYPE.into(), message::INTENT.into());
            }
            (*i).outbox.push_back(json::encode(&m));
        }
        // And the cancellations asked of executors, each handed out once.
        for (intent_id, reason) in (*i).kernel.take_cancellations() {
            let m = Value::map([(message::TYPE, message::CANCEL.into()), ("intent_id", intent_id.as_str().into()), ("reason", reason.as_str().into())]);
            (*i).outbox.push_back(json::encode(&m));
        }
        Ok(())
    })) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_receive(i: *mut AlInstance, message: AlView) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    let bytes = match view_bytes(message) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<AlStatus> {
        let v = json::parse_bytes(bytes)?;
        let mtype = nexus::message::req_str(&v, message::TYPE)?;
        if mtype == message::AGENT_CREATE {
            let id = nexus::message::req_str(&v, message::AGENT_ID)?;
            let arch = v.get(message::ARCHETYPE).and_then(Value::as_str).unwrap_or("default");
            let mut record = AgentRecord::new(&id, arch);
            // The observer policies the host grants the actor (I-06), when the message names any.
            record.observer_policies = v
                .get(message::OBSERVER_POLICIES)
                .and_then(Value::as_list)
                .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            (*i).kernel.create_agent(record)?;
            (*i).outbox.push_back(json::encode(&Value::map([(message::TYPE, message::AGENT_CREATED.into()), (message::AGENT_ID, id.as_str().into())])));
        } else if mtype == message::AGENT_RETIRE {
            let id = nexus::message::req_str(&v, message::AGENT_ID)?;
            (*i).kernel.retire_agent(&id)?;
            let event = crate::vocabulary::event::AGENT_RETIRED;
            (*i).kernel.record_event(&id, event, &id, "RETIRED");
            (*i).outbox.push_back(json::encode(&Value::map([(message::TYPE, event.into()), (message::AGENT_ID, id.as_str().into())])));
        } else if mtype == message::OBSERVATION {
            // An inbound event (spec 16): one observation for one recipient, queued for the next step.
            let obs = Observation::from_value(&v).ok_or_else(|| NexusError::new(ErrorCode::InvalidSchema, "an observation names its recipient, subject and predicate"))?;
            let kernel = &mut (*i).kernel;
            if !kernel.agents.contains_key(&obs.recipient) && !kernel.collectives.contains_key(&obs.recipient) {
                return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown recipient {}", obs.recipient)));
            }
            // A full queue is the one refusal the header has its own status for.
            if let Err(e) = kernel.push_observation(obs) {
                return if e.code == ErrorCode::WorkLimitReached { Ok(AL_BACKPRESSURE) } else { Err(e) };
            }
        } else if mtype == message::OUTCOME {
            // The response to an executor intent (spec 16). An executor that says who it is (`executor_id` with
            // `execution_epoch`, read with the outcome) is checked against the actor's lease; one that does not is
            // taken as the executor the intent went to; one of the two alone is malformed.
            let outcome = ActionOutcome::from_value(&v)?;
            match ActionOutcome::reporter_of(&v)? {
                Some((executor, epoch)) => (*i).kernel.apply_outcome_from(outcome, &executor, epoch)?,
                None => (*i).kernel.apply_outcome(outcome)?,
            };
        } else if mtype == message::INTERRUPT {
            // Urgent work (spec 15: "Interrupt: Request an execution safe point or cancellation"; addendum A4.5): the
            // actor's interruptible activities in the conflict scope are suspended. What their executors are asked to
            // stop leaves through `al_poll` as a `cancel` at the next step; an action that may not be interrupted runs
            // to its outcome (spec 9.2).
            let agent_id = nexus::message::req_str(&v, message::AGENT_ID)?;
            let scope = nexus::message::req_str(&v, message::CONFLICT_SCOPE)?;
            let cause = nexus::message::req_str(&v, message::CAUSE)?;
            if !(*i).kernel.agents.contains_key(&agent_id) {
                return Err(NexusError::new(ErrorCode::UnknownReference, format!("unknown actor {agent_id}")));
            }
            (*i).kernel.interrupt_for_urgent(&agent_id, &scope, &cause)?;
        } else {
            // Nothing is accepted and dropped.
            return Err(NexusError::new(ErrorCode::Unsupported, format!("animus takes agent.create, agent.retire, observation, outcome and interrupt; not {mtype}")));
        }
        Ok(AL_OK)
    })) {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_poll(i: *mut AlInstance, out: *mut AlBuffer) -> AlStatus {
    if i.is_null() || out.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    *out = AlBuffer::empty();
    match catch_unwind(AssertUnwindSafe(|| {
        if let Some(m) = (*i).outbox.pop_front() {
            *out = AlBuffer::from_string(m);
            AL_OK
        } else {
            AL_EMPTY
        }
    })) {
        Ok(st) => st,
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_query(i: *mut AlInstance, query: AlView, out: *mut AlBuffer) -> AlStatus {
    if i.is_null() || out.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    *out = AlBuffer::empty();
    let bytes = match view_bytes(query) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<Value> {
        let q = if bytes.is_empty() { Value::map([]) } else { json::parse_bytes(bytes)? };
        let kind = q.get("kind").and_then(Value::as_str).unwrap_or("inspect");
        match kind {
            "inspect" => {
                let insp = (*i).kernel.inspect();
                Ok(Value::map([
                    ("tick", insp.tick.into()),
                    ("state", insp.state.as_str().into()),
                    ("agents", (insp.active_agents as i64).into()),
                    ("state_hash", insp.state_hash.as_str().into()),
                ]))
            }
            "agents" => Ok(Value::List(
                (*i).kernel
                    .agents
                    .iter()
                    .map(|(id, _)| {
                        (*i).kernel
                            .settled_agent(id)
                            .expect("the iterated actor is held")
                            .to_value()
                    })
                    .collect(),
            )),
            other => Err(NexusError::new(ErrorCode::InvalidSchema, format!("unknown query {other:?}"))),
        }
    })) {
        Ok(Ok(v)) => {
            *out = AlBuffer::from_string(json::encode(&v));
            AL_OK
        }
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_snapshot(i: *mut AlInstance, out: *mut AlBuffer) -> AlStatus {
    if i.is_null() || out.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    *out = AlBuffer::empty();
    match catch_unwind(AssertUnwindSafe(|| {
        let snap = (*i).kernel.export_snapshot();
        *out = AlBuffer::from_string(json::encode(&snap));
    })) {
        Ok(()) => AL_OK,
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_restore(i: *mut AlInstance, snapshot: AlView) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    let bytes = match view_bytes(snapshot) {
        Ok(b) => b,
        Err(c) => return c,
    };
    match catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        let v = json::parse_bytes(bytes)?;
        (*i).kernel.restore_snapshot(&v)?;
        // What waited in the outbox belonged to the state being replaced. The restored journal holds the intents of the
        // state it restores: one still dispatched goes out at the next poll, one an executor already had is reconciled
        // with its owner (spec 17).
        (*i).outbox.clear();
        Ok(())
    })) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_pause(i: *mut AlInstance) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| (*i).kernel.pause())) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_drain(i: *mut AlInstance) -> AlStatus {
    if i.is_null() {
        return AL_INVALID_ARGUMENT;
    }
    match catch_unwind(AssertUnwindSafe(|| (*i).kernel.drain())) {
        Ok(Ok(())) => AL_OK,
        Ok(Err(e)) => err_status(&e),
        Err(_) => AL_INTERNAL_ERROR,
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_destroy(i: *mut AlInstance) {
    if !i.is_null() {
        drop(Box::from_raw(i));
    }
}

#[no_mangle]
pub unsafe extern "C" fn al_buffer_free(buffer: AlBuffer) {
    if !buffer.data.is_null() {
        let slice = std::ptr::slice_from_raw_parts_mut(buffer.data, buffer.len);
        drop(Box::from_raw(slice));
    }
}
