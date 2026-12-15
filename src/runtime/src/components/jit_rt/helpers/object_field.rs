#![allow(dangerous_implicit_autorefs)]
//! JIT field-access helpers — thin adapters over [`crate::exec::ops::object`]:
//! register read/write plus mapping `OpError` to the pending-exception channel
//! ([`super::raise`]). The semantics (FieldIC, stack objects, `Length` pseudo-fields,
//! boxed structs, write barrier, null → `NullReferenceException`) live in objops,
//! shared with the interpreter.
//!
//! They are the slow path of the native field IC (`jit::translate::field_ic`): a site
//! whose inline guard misses — null or non-object receiver, a type or cell kind entry 0
//! does not cache yet — calls them, and they install the site's IC.

use crate::metadata::dispatch::FieldIC;

use crate::components::jit_rt::runtime::frame::JitFrame;
use crate::vm::VmContext;
use super::{raise, vm_ctx_ref};

#[inline(always)]
unsafe fn ic_ref<'a>(ic_ptr: *const FieldIC) -> Option<&'a FieldIC> {
    ic_ptr.as_ref()
}

#[cfg(test)]
thread_local! {
    /// Test probe: calls of the two helpers on this thread — which accesses left the native path.
    pub(crate) static HELPER_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline(always)]
fn note_helper_call() {
    #[cfg(test)]
    HELPER_CALLS.with(|c| c.set(c.get() + 1));
}

/// `FieldGet` helper. `ic_ptr` = the site's `FieldIC` (stable pointer baked at codegen; may be null).
pub(crate) unsafe extern "C" fn jit_field_get(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, obj: u32,
    field_name_ptr: *const u8, field_name_len: usize,
    ic_ptr: *const FieldIC,
) -> u8 {
    note_helper_call();
    let field_name = super::baked_str(field_name_ptr, field_name_len);
    let recv = match super::argument(&(*frame).regs, obj) {
        Ok(value) => value,
        Err(e) => return raise(ctx, e.into()),
    };
    match crate::exec::ops::object::field_get(vm_ctx_ref(ctx), recv, field_name, ic_ref(ic_ptr)) {
        Ok(v) => { (*frame).regs[dst as usize] = v; 0 }
        Err(e) => raise(ctx, e),
    }
}

/// `FieldSet` helper (write barrier + primitive-slot type check inside objops).
pub(crate) unsafe extern "C" fn jit_field_set(
    frame: *mut JitFrame, ctx: *const VmContext,
    obj: u32,
    field_name_ptr: *const u8, field_name_len: usize, val: u32,
    ic_ptr: *const FieldIC,
) -> u8 {
    note_helper_call();
    let field_name = super::baked_str(field_name_ptr, field_name_len);
    let regs = &(*frame).regs;
    let operands = super::argument(regs, obj)
        .and_then(|recv| super::argument(regs, val).map(|value| (recv, value)));
    let (recv, value) = match operands {
        Ok(pair) => pair,
        Err(e) => return raise(ctx, e.into()),
    };
    match crate::exec::ops::object::field_set(vm_ctx_ref(ctx), recv, field_name, value, ic_ref(ic_ptr)) {
        Ok(()) => 0,
        Err(e) => raise(ctx, e),
    }
}

#[cfg(test)]
#[path = "object_field_tests.rs"]
mod object_field_tests;
