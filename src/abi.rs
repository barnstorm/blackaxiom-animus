//! Native C ABI implementing `include/animus_sdk.h` (spec 16, V-020).
//! Panics never cross the boundary; buffers are allocated by the library and freed with `al_buffer_free`.

use crate::kernel::{AnimusKernel, KernelConfig};
use crate::types::AgentRecord;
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
        ErrorCode::Unsupported | ErrorCode::MissingCapability => AL_UNSUPPORTED,
        ErrorCode::DuplicateConflict | ErrorCode::RevisionConflict => AL_CONFLICT,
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
        for sc in scopes {
            (*i).kernel.register_authority(&sc, &id)?;
        }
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
    match catch_unwind(AssertUnwindSafe(|| (*i).kernel.step(target_tick, work_budget as usize))) {
        Ok(Ok(_)) => AL_OK,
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
    match catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        let v = json::parse_bytes(bytes)?;
        let mtype = nexus::message::req_str(&v, "type")?;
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
            (*i).outbox.push_back(json::encode(&Value::map([("type", message::AGENT_CREATED.into()), (message::AGENT_ID, id.as_str().into())])));
        }
        Ok(())
    })) {
        Ok(Ok(())) => AL_OK,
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
            "agents" => Ok(Value::List((*i).kernel.agents.values().map(AgentRecord::to_value).collect())),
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
        (*i).kernel.restore_snapshot(&v)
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
