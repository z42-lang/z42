//! Heap, array, field, static, struct, closure, ref, native, and pin leaf instruction handlers.

use std::sync::atomic::{AtomicU32, Ordering};

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrAuxSite, IrFunction, IrInsn, IrType};
use z42_rs::engine::services::{PinOpKind, RefOpKind, TypeOpKind};
use z42_abi::types::{value_tag, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

use crate::exec::{fast_mem, frame_call_failed, locate_error, take_exception_or_fatal};
use crate::runtime::frame::InterpFrame;
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::{get_reg, StepResult};

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
pub(super) unsafe fn exec_leaf_memory(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    ir: &IrFunction,
    _reg_types: &[IrType],
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    insn: &IrInsn,
) -> StepResult {
    let func = plan.func;
    match *insn {
        IrInsn::LoadFn { dst, site } => {
            let IrAuxSite::LoadFn {
                func: fname,
                baked_id,
                token_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.load_fn)(
                    thread, module, baked_id, token_ptr, fname, &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::MkClos { dst, site } => {
            let IrAuxSite::MkClos {
                fn_name,
                captures,
                baked_id,
                token_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.mk_closure)(
                    thread,
                    module,
                    baked_id,
                    token_ptr,
                    fn_name,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    captures.ptr,
                    captures.len,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Arrays ──────────────────────────────────────────────────────────
        IrInsn::ArrayNew { dst, size, site } => {
            let IrAuxSite::ArrayNew {
                elem_tag,
                stack_alloc,
                type_param_kind,
                type_param_index,
                array_type_raw,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let sz = get_reg!(engine, thread, func, block_idx, instr_idx, frame, size);
            let owner = if type_param_kind == 2 {
                ir.owner_type
            } else {
                AbiStr::EMPTY
            };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.array.array_new)(
                    thread,
                    sz,
                    elem_tag,
                    stack_alloc,
                    &mut frame.native.frame_id,
                    array_type_raw,
                    type_param_index,
                    type_param_kind,
                    owner,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ArrayNewLit { dst, site } => {
            let IrAuxSite::ArrayNewLit {
                elems,
                stack_alloc,
                array_type_raw,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.array.array_new_lit)(
                    thread,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    elems.ptr,
                    elems.len,
                    stack_alloc,
                    &mut frame.native.frame_id,
                    array_type_raw,
                    frame.native.method_type_args,
                    frame.recv0_ptr(),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            // `try_inline_array_get` only succeeds on non-Struct array modes where `erased`
            // is a no-op; Struct arrays fall through to `array_get_frame` with `erased` intact.
            if let (Ok(av), Ok(iv)) = (frame.get(arr), frame.get(idx)) {
                if let Some(val) =
                    unsafe { fast_mem::try_inline_array_get(&engine.services.layout, av, iv) }
                {
                    frame.set(dst, val);
                    return StepResult::Continue;
                }
            }
            frame.ensure_reg(dst);
            let rc = unsafe {
                (engine.services.array.array_get_frame)(
                    &mut frame.native,
                    thread,
                    dst,
                    arr,
                    idx,
                    erased,
                )
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::ArraySet { arr, idx, val } => {
            if let (Ok(av), Ok(iv), Ok(vv)) = (frame.get(arr), frame.get(idx), frame.get(val)) {
                if unsafe {
                    fast_mem::try_inline_array_set_prim(&engine.services.layout, ir, av, iv, vv)
                } {
                    return StepResult::Continue;
                }
            }
            let rc = unsafe {
                (engine.services.array.array_set_frame)(&mut frame.native, thread, arr, idx, val)
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::ArrayLen { dst, arr } => {
            let av = get_reg!(engine, thread, func, block_idx, instr_idx, frame, arr);
            if let Some(len) = unsafe { fast_mem::try_inline_array_len(&engine.services.layout, av) } {
                frame.set(dst, AbiValue::from_i64(len));
                return StepResult::Continue;
            }
            let mut len: i64 = 0;
            let st = unsafe { (engine.services.array.array_len)(thread, av, &mut len) };
            if st == ComponentStatus::OK {
                frame.set(dst, AbiValue::from_i64(len));
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Objects / Fields / Statics / Type ops ───────────────────────────
        IrInsn::Typeof { dst, site } => {
            let IrAuxSite::Typeof {
                type_name,
                type_args,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let mut req = z42_rs::engine::services::AbiTypeOpReq::new(TypeOpKind::Typeof);
            req.target_name = type_name;
            req.type_args = type_args;
            req.mta = frame.native.method_type_args;
            req.recv0 = frame.recv0_ptr();
            req.frame_id_ptr = &mut frame.native.frame_id;
            let mut out = AbiValue::NULL;
            let st = unsafe { (engine.services.object.type_op)(thread, module, &req, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::FieldGet {
            dst,
            obj,
            ic_ptr,
            name_idx,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            if let Some(val) =
                unsafe { fast_mem::try_inline_field_get(&engine.services.layout, ov, ic_ptr) }
            {
                frame.set(dst, val);
                return StepResult::Continue;
            }
            let field_name = unsafe { ir.strs()[name_idx as usize] };
            if ov.tag == value_tag::ARRAY
                && matches!(unsafe { field_name.as_str() }, "Length" | "Count")
            {
                if let Some(len) =
                    unsafe { fast_mem::try_inline_array_len(&engine.services.layout, ov) }
                {
                    frame.set(dst, AbiValue::from_i64(len));
                    return StepResult::Continue;
                }
            }
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.object.field_get)(thread, module, ic_ptr, ov, field_name, &mut out)
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::FieldSet {
            obj,
            val,
            ic_ptr,
            name_idx,
        } => {
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            if unsafe {
                fast_mem::try_inline_field_set(&engine.services.layout, ir, ov, vv, ic_ptr)
            } {
                return StepResult::Continue;
            }
            let field_name = unsafe { ir.strs()[name_idx as usize] };
            let st = unsafe {
                (engine.services.object.field_set)(thread, module, ic_ptr, ov, field_name, vv)
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::IsInstance { dst, obj, site } => {
            let IrAuxSite::TypeCheck {
                class_name,
                type_key_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut req = z42_rs::engine::services::AbiTypeOpReq::new(TypeOpKind::IsInstance);
            req.site_ptr = type_key_ptr;
            req.val = ov;
            req.target_name = class_name;
            req.mta = frame.native.method_type_args;
            req.recv0 = frame.recv0_ptr();
            req.frame_id_ptr = &mut frame.native.frame_id;
            let mut out = AbiValue::NULL;
            let st = unsafe { (engine.services.object.type_op)(thread, module, &req, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::AsCast { dst, obj, site } => {
            let IrAuxSite::TypeCheck {
                class_name,
                type_key_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut req = z42_rs::engine::services::AbiTypeOpReq::new(TypeOpKind::AsCast);
            req.site_ptr = type_key_ptr;
            req.val = ov;
            req.target_name = class_name;
            req.mta = frame.native.method_type_args;
            req.recv0 = frame.recv0_ptr();
            req.frame_id_ptr = &mut frame.native.frame_id;
            let mut out = AbiValue::NULL;
            let st = unsafe { (engine.services.object.type_op)(thread, module, &req, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StaticGet {
            dst,
            site,
            cell_ptr,
            epoch_ptr,
        } => {
            if let Some(val) =
                unsafe { fast_mem::try_inline_static_get(&engine.services.layout, cell_ptr, epoch_ptr) }
            {
                frame.set(dst, val);
                return StepResult::Continue;
            }
            let IrAuxSite::StaticField {
                field,
                field_id,
                token_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let fid = if !token_ptr.is_null() {
                unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
            } else {
                field_id
            };
            let mut out = AbiValue::NULL;
            let st =
                unsafe { (engine.services.object.static_get)(thread, module, fid, field, &mut out) };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StaticSet {
            val,
            site,
            cell_ptr,
            epoch_ptr,
        } => {
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            if unsafe {
                fast_mem::try_inline_static_set(&engine.services.layout, cell_ptr, epoch_ptr, vv)
            } {
                return StepResult::Continue;
            }
            let IrAuxSite::StaticField {
                field,
                field_id,
                token_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let fid = if !token_ptr.is_null() {
                unsafe { &*token_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed)
            } else {
                field_id
            };
            let st = unsafe { (engine.services.object.static_set)(thread, module, fid, field, vv) };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }

        // ── Structs & Generics ──────────────────────────────────────────────
        IrInsn::StructAlloc { dst, site } => {
            let IrAuxSite::StructAlloc {
                type_name,
                size,
                site_ptr,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            frame.ensure_reg(dst);
            if site_ptr.is_null()
                || unsafe {
                    (engine.services.structs.struct_alloc_cached_frame)(
                        &mut frame.native,
                        thread,
                        dst,
                        site_ptr,
                    )
                } != 0
            {
                unsafe {
                    (engine.services.structs.struct_alloc_frame)(
                        &mut frame.native,
                        thread,
                        dst,
                        type_name.ptr,
                        type_name.len,
                        size,
                        site_ptr,
                    );
                }
            }
            StepResult::Continue
        }
        IrInsn::StructCopy { dst, src, size } => {
            let rc = unsafe {
                (engine.services.structs.struct_copy_frame)(&mut frame.native, thread, dst, src, size)
            };
            if rc == 0 {
                StepResult::Continue
            } else {
                unsafe { frame_call_failed(engine, thread, func, block_idx, instr_idx, rc) }
            }
        }
        IrInsn::StructCopyDynamic { dst, src } => {
            let dv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, dst);
            let sv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let st =
                unsafe { (engine.services.structs.struct_copy_dynamic)(thread, module, dv, sv) };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StructFieldGetPrim { dst, base, site } => {
            let IrAuxSite::StructFieldPrim {
                root_type,
                path,
                cache_ptr,
                kind,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            frame.ensure_reg(dst);
            if !cache_ptr.is_null()
                && unsafe {
                    (engine.services.structs.struct_field_get_cached_frame)(
                        &mut frame.native,
                        thread,
                        dst,
                        base,
                        kind,
                        cache_ptr,
                    )
                } == 0
            {
                return StepResult::Continue;
            }
            let bv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, base);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.struct_field_get_prim)(
                    thread, bv, root_type, path, kind, cache_ptr, &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::StructFieldSetPrim { base, val, site } => {
            let IrAuxSite::StructFieldPrim {
                root_type,
                path,
                cache_ptr,
                kind,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            if !cache_ptr.is_null()
                && unsafe {
                    (engine.services.structs.struct_field_set_cached_frame)(
                        &mut frame.native,
                        thread,
                        base,
                        val,
                        kind,
                        cache_ptr,
                    )
                } == 0
            {
                return StepResult::Continue;
            }
            let bv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, base);
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, val);
            let st = unsafe {
                (engine.services.structs.struct_field_set_prim)(
                    thread, bv, root_type, path, kind, cache_ptr, vv,
                )
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::DefaultOf { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::DefaultOf,
                u32::from(param_index),
            )
        },
        IrInsn::MethodTypeArg { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::MethodTypeArg,
                u32::from(param_index),
            )
        },
        IrInsn::LoadMethodWitness { dst, slot } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::LoadMethodWitness,
                u32::from(slot),
            )
        },
        IrInsn::MethodStructAlloc { dst, param_index } => {
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.method_struct_alloc)(
                    thread,
                    module,
                    &mut frame.native.frame_id,
                    frame.native.method_type_args,
                    u32::from(param_index),
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::MethodDefault { dst, param_index } => unsafe {
            exec_simple_type_op(
                engine,
                thread,
                module,
                func,
                frame,
                block_idx,
                instr_idx,
                dst,
                TypeOpKind::MethodDefault,
                u32::from(param_index),
            )
        },

        // ── Address-of & Native Interop / Pinning ───────────────────────────
        IrInsn::LoadLocalAddr { dst, slot } => {
            frame.ensure_reg(slot);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadLocalAddr,
                    &mut frame.native.frame_id,
                    AbiValue::NULL,
                    AbiValue::NULL,
                    slot,
                    AbiStr::EMPTY,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::LoadElemAddr { dst, arr, idx } => {
            let av = get_reg!(engine, thread, func, block_idx, instr_idx, frame, arr);
            let iv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, idx);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadElemAddr,
                    &mut frame.native.frame_id,
                    av,
                    iv,
                    0,
                    AbiStr::EMPTY,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::LoadFieldAddr { dst, obj, name_idx } => {
            let field = unsafe { ir.strs()[name_idx as usize] };
            let ov = get_reg!(engine, thread, func, block_idx, instr_idx, frame, obj);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.structs.ref_op)(
                    thread,
                    module,
                    RefOpKind::LoadFieldAddr,
                    &mut frame.native.frame_id,
                    ov,
                    AbiValue::NULL,
                    0,
                    field,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::CallNative { dst, site } => {
            let IrAuxSite::CallNative {
                module: mod_name,
                type_name,
                symbol,
                args,
                linear_offset,
            } = (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.call_native)(
                    thread,
                    module,
                    mod_name,
                    type_name,
                    symbol,
                    frame.regs().as_ptr(),
                    frame.regs().len(),
                    args.ptr,
                    args.len,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else if st == ComponentStatus::UNAVAILABLE {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::CallNativeVtable { site, .. } => {
            let IrAuxSite::CallNativeVtable { slot, linear_offset, .. } =
                (unsafe { ir.aux_sites()[site as usize] })
            else {
                return StepResult::InternalError;
            };
            let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(&engine.services, thread, linear_offset) };
            let st = unsafe { (engine.services.dispatch.call_native_vtable)(thread, slot) };
            unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
        }
        IrInsn::PinPtr { dst, src } => {
            let sv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, src);
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (engine.services.dispatch.pin_op)(
                    thread,
                    module,
                    PinOpKind::PinPtr,
                    &mut frame.native.frame_id,
                    sv,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                frame.set(dst, out);
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        IrInsn::UnpinPtr { view } => {
            let vv = get_reg!(engine, thread, func, block_idx, instr_idx, frame, view);
            let st = unsafe {
                (engine.services.dispatch.pin_op)(
                    thread,
                    module,
                    PinOpKind::UnpinPtr,
                    &mut frame.native.frame_id,
                    vv,
                    core::ptr::null_mut(),
                )
            };
            if st == ComponentStatus::OK {
                StepResult::Continue
            } else {
                unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
            }
        }
        _ => StepResult::InternalError,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn exec_simple_type_op(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    frame: &mut InterpFrame,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    op: TypeOpKind,
    arg_u32: u32,
) -> StepResult {
    let mut req = z42_rs::engine::services::AbiTypeOpReq::new(op);
    req.mta = frame.native.method_type_args;
    req.recv0 = frame.recv0_ptr();
    req.frame_id_ptr = &mut frame.native.frame_id;
    req.arg_u32 = arg_u32;
    let mut out = AbiValue::NULL;
    let st = unsafe { (engine.services.object.type_op)(thread, module, &req, &mut out) };
    if st == ComponentStatus::OK {
        frame.set(dst, out);
        StepResult::Continue
    } else {
        unsafe { take_exception_or_fatal(engine, thread, func, block_idx, instr_idx, st) }
    }
}

