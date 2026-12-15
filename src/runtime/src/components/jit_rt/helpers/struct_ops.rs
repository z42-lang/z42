#![allow(dangerous_implicit_autorefs)]
//! add-struct-jit-value-path (P5): JIT helpers for the blob value-type
//! instructions (`StructAlloc` / `StructCopy` / `StructFieldGetPrim` /
//! `StructFieldSetPrim`).
//!
//! # Model
//! These mirror interpreter struct operations but read
//! and write the `JitFrame` register file instead of an interp `Frame`. All the
//! real work — arena allocation, the byte<->`Value` codec, and the base-polymorphic
//! dispatch (arena `StructRef` / heap `Object` inline field / `StructRefHeap` array
//! element) — is the *same* code: each helper calls the frame-agnostic `*_val` core
//! in `exec_struct`, so interp and JIT stay byte-for-byte identical in semantics.
//!
//! This is the **helper-bridge** design (P5-A): the struct op itself runs at
//! interpreter speed inside the helper, but the surrounding arithmetic / control
//! flow / calls are native — so a function that *touches* a struct is no longer
//! forced back to the interpreter wholesale. Emitting the leaf byte load/store as
//! native cranelift code (skipping the helper call) is Deferred (P5-B) — see
//! `变更 add-struct-jit-value-path/design.md` Decision D1.
//!
//! # frame_id
//! A `Value::StructRef` carries the id of the frame that allocated it, used by the
//! shared per-context arena's staleness guard. Deref of an existing handle reads
//! the id embedded in the handle (not the current frame), so only the *allocation*
//! sites ([`frame_id_of`]) need the current frame's id — assigned lazily from
//! `ThreadExecState::next_frame_id()` the first time this frame allocates a struct. `0`
//! means "not yet allocated"; `next_frame_id()` never returns `0`.

use crate::exec::ops::structs;
use crate::exec::ops::scalar::reg_ref;
use crate::object::Value;
use crate::components::jit_rt::runtime::frame::JitFrame;
use crate::vm::VmContext;
use super::{set_exception, vm_ctx_ref};

/// Lazily assign (and return) this JIT frame's monotonic id, so a `StructRef` it
/// allocates participates in the arena staleness guard exactly like an interp
/// frame. Called only from allocation sites (StructAlloc / unbox / array copy-out).
#[inline]
pub(super) unsafe fn frame_id_of(frame: *mut JitFrame, ctx: *const VmContext) -> u32 {
    if (*frame).frame_id == 0 {
        (*frame).frame_id = vm_ctx_ref(ctx).exec().next_frame_id();
    }
    (*frame).frame_id
}

/// `StructAlloc dst, type_name, size` — allocate a zero-initialized blob in the
/// per-context struct arena; `regs[dst]` = `StructRef` handle. Infallible
/// (arena allocation cannot fail), so no u8 return / exception path.
pub(crate) unsafe extern "C" fn jit_struct_alloc(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, type_ptr: *const u8, type_len: usize, size: u32,
    site: *const crate::object::StructTypeCell,
) {
    let type_name = std::str::from_utf8(std::slice::from_raw_parts(type_ptr, type_len))
        .unwrap_or("<invalid>");
    let fid = frame_id_of(frame, ctx);
    // The site cell is baked at translate time and lives in the function's site table.
    let v = structs::struct_alloc_at(vm_ctx_ref(ctx), fid, type_name, size, &*site);
    (*frame).regs[dst as usize] = v;
}

/// Allocate a blob for a method type argument, sharing the interpreter's layout lookup.
pub(crate) unsafe extern "C" fn jit_method_struct_alloc(
    frame: *mut JitFrame, ctx: *const VmContext, dst: u32, param_index: u32,
) -> u8 {
    let frame_id = frame_id_of(frame, ctx);
    let frame = &mut *frame;
    let vm = vm_ctx_ref(ctx);
    match structs::method_struct_alloc(vm, super::jit_module(ctx), frame_id, frame.method_type_args, param_index as usize) {
        Ok(value) => { frame.regs[dst as usize] = value; 0 }
        Err(thrown) => { set_exception(vm, thrown); 1 }
    }
}

#[inline]
fn copy_operands(regs: &[Value], dst: u32, src: u32) -> anyhow::Result<(&Value, &Value)> {
    Ok((reg_ref(regs, dst)?, reg_ref(regs, src)?))
}

/// `StructCopy dst, src, size` — value-semantics blob copy (assign/param/return).
/// Returns 0 on success, 1 (+ pending exception) on a stale/mismatched handle.
pub(crate) unsafe extern "C" fn jit_struct_copy(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, src: u32, size: u32,
) -> u8 {
    let result = copy_operands(&(*frame).regs, dst, src)
        .and_then(|(dst, src)| structs::struct_copy_val(vm_ctx_ref(ctx), dst, src, size));
    match result {
        Ok(()) => 0,
        Err(e) => super::raise(ctx, e.into()),
    }
}

/// Copy between same-type arena slots whose layout is only known at runtime.
pub(crate) unsafe extern "C" fn jit_struct_copy_dynamic(
    frame: *mut JitFrame, ctx: *const VmContext, dst: u32, src: u32,
) -> u8 {
    let vm = vm_ctx_ref(ctx);
    let regs = &(*frame).regs;
    // Invalid registers are VM errors. A valid pair can still throw a managed layout error.
    let (dst, src) = match copy_operands(regs, dst, src) {
        Ok(pair) => pair,
        Err(e) => return super::raise(ctx, e.into()),
    };
    match structs::struct_copy_dynamic(vm, super::jit_module(ctx), dst, src) {
        Ok(()) => 0,
        Err(thrown) => { set_exception(vm, thrown); 1 }
    }
}

/// 把 (ptr, len) 还原成 `&str` / `&[u16]`。SAFETY：指向模块函数体里的解码结果
/// （`str_val` / `path_val` 打的常量），生命周期覆盖这段 JIT 代码。
#[inline]
unsafe fn root_and_path<'a>(
    root_ptr: *const u8, root_len: u64, path_ptr: *const u16, path_len: u64,
) -> (&'a str, &'a [u16]) {
    let root = std::str::from_utf8_unchecked(std::slice::from_raw_parts(root_ptr, root_len as usize));
    let path = std::slice::from_raw_parts(path_ptr, path_len as usize);
    (root, path)
}

/// `StructFieldGetPrim dst, base, (root_type, path), kind` — read the named leaf
/// (base = arena `StructRef` / heap `Object` inline field / `StackObject` /
/// `BoxedStruct` / `StructRefHeap` array element). Returns 0 on success,
/// 1 (+ exception) on a bad base / layout / path.
///
/// symbolic-struct-field-access P2：解析走 `structs::resolve_field_path` ——
/// 与 interp **同一个**实现。struct 路径上「判据两侧各抄一份」正是本 change 要消掉的东西，
/// 所以这里不重写一份解析。
pub(crate) unsafe extern "C" fn jit_struct_field_get_prim(
    frame: *mut JitFrame, ctx: *const VmContext,
    dst: u32, base: u32,
    root_ptr: *const u8, root_len: u64, path_ptr: *const u16, path_len: u64,
    kind: u8,
) -> u8 {
    let (root, path) = root_and_path(root_ptr, root_len, path_ptr, path_len);
    let vm = vm_ctx_ref(ctx);
    super::scalar_op(frame, ctx, dst, |regs| {
        let base = reg_ref(regs, base)?;
        let off = structs::resolve_for_access(vm, root, path, base, "StructFieldGetPrim")?;
        crate::exec::ops::object::struct_field_get_val(vm, base, off, kind)
    })
}

/// `StructFieldSetPrim base, (root_type, path), kind, val` — write the named leaf in
/// place (heap bases route reference-leaf writes through a write barrier). Returns 0
/// on success, 1 (+ exception) on a bad base / layout / path.
pub(crate) unsafe extern "C" fn jit_struct_field_set_prim(
    frame: *mut JitFrame, ctx: *const VmContext,
    base: u32,
    root_ptr: *const u8, root_len: u64, path_ptr: *const u16, path_len: u64,
    kind: u8, val: u32,
) -> u8 {
    let (root, path) = root_and_path(root_ptr, root_len, path_ptr, path_len);
    let vm = vm_ctx_ref(ctx);
    let regs = &(*frame).regs;
    let write = || {
        let base = reg_ref(regs, base)?;
        let off = structs::resolve_for_access(vm, root, path, base, "StructFieldSetPrim")?;
        crate::exec::ops::object::struct_field_set_val(vm, base, off, kind, reg_ref(regs, val)?)
    };
    match write() {
        Ok(())  => 0,
        Err(e) => super::raise(ctx, e.into()),
    }
}

#[cfg(test)]
#[path = "struct_ops_tests.rs"]
mod struct_ops_tests;
