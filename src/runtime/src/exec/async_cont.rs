//! Stackless-on-unwind / stackful-on-fast-path `Continuation` capture, `O(1)`
//! inner-loop resumption, and `sync` blocking bridge (`block_on_continuation`).

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::interp::frame::Frame;
use crate::exec::interp::run::{resume_function_body, ResumeEntry};
use crate::exec::ops::object::struct_leaf::as_struct_ref;
use crate::exec::ops::structs::{box_struct_slot, struct_copy_val, unbox_struct};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::dispatch::fn_by_id;
use crate::metadata::{is_suspend_builtin_name, Function, Module};
use crate::object::{
    alloc_continuation, continuation_live_values, continuation_meta, continuation_next,
    set_continuation_next, ContinuationMeta, ObjRef, Value,
};
use crate::vm::VmContext;
use crate::zpkg::ir::{Instruction, METHOD_FLAG_SRET};
use anyhow::{anyhow, bail, Result};
use smallvec::SmallVec;
use std::sync::Arc;

/// Outcome of driving one scheduling quantum on a suspended `Continuation` chain.
pub(crate) enum ContinuationStep {
    /// The entire chain finished with a final return value or uncaught exception.
    Completed(ExecOutcome),
    /// The active inner frame yielded/suspended again; `head` is the new innermost
    /// leaf continuation already spliced onto any remaining outer parent frames.
    Yielded { head: ObjRef },
}

pub(crate) enum StepInput {
    Value(Value),
    Thrown(Value),
}

struct ActiveAsyncParentGuard<'a> {
    ctx: &'a VmContext,
}

impl<'a> ActiveAsyncParentGuard<'a> {
    fn enter(ctx: &'a VmContext, initial_parent: Option<ObjRef>, split_depth: usize) -> Self {
        ctx.exec().push_active_async_parent(initial_parent, split_depth);
        Self { ctx }
    }
}

impl Drop for ActiveAsyncParentGuard<'_> {
    fn drop(&mut self) {
        self.ctx.exec().pop_active_async_parent();
    }
}

/// Push a leaf yield sentinel continuation onto `ctx.exec().async_cont` (`__async_yield`).
pub(crate) fn push_yield_sentinel(ctx: &VmContext) -> Result<()> {
    push_park_sentinel(ctx, 0)
}

/// Push a leaf park sentinel continuation carrying `wait_slot_id` (`0` = plain yield).
pub(crate) fn push_park_sentinel(ctx: &VmContext, wait_slot_id: u64) -> Result<()> {
    let meta = Arc::new(ContinuationMeta::park_sentinel(wait_slot_id));
    let val = alloc_continuation(ctx.heap(), meta, &[]);
    let Value::Object(obj) = val else {
        bail!("push_park_sentinel: alloc_continuation did not return an object");
    };
    ctx.exec().set_async_cont(obj, obj);
    Ok(())
}

/// Capture an interpreter or JIT activation frame at a suspend site and link it
/// onto the tail of the currently unwinding `Continuation` chain.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_frame(
    ctx: &VmContext,
    func: &Function,
    block_idx: usize,
    suspend_instr_idx: usize,
    call_site_offset: u32,
    dst_reg: u32,
    raw_val: Value,
    regs: &[Value],
    method_type_args: &[String],
) -> Result<()> {
    let Some((head, tail)) = ctx.exec().take_async_cont() else {
        bail!("__async_suspend slow path entered without a pending continuation chain");
    };
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(Value::Object(head));

    let expects_sret = matches!(raw_val, Value::StructRef { .. });
    let return_sret_reg =
        (func.method_flags & METHOD_FLAG_SRET != 0).then_some(func.param_count as u32);
    let live_regs = func.live_regs_after_suspend(block_idx, suspend_instr_idx);

    let mut live_values = Vec::with_capacity(live_regs.len());
    let mut struct_flags = Vec::with_capacity(live_regs.len());
    let mut boxed_cache: SmallVec<[((u32, u32), Value); 4]> = SmallVec::new();

    for &reg_u16 in live_regs {
        let val = regs.get(reg_u16 as usize).copied().unwrap_or(Value::Null);
        if let Value::StructRef { idx, frame_id } = val {
            let boxed = if let Some(&(_, cached)) =
                boxed_cache.iter().find(|&&(k, _)| k == (idx, frame_id))
            {
                cached
            } else {
                let b = box_struct_slot(ctx, idx, frame_id)?;
                pins.pin(b);
                boxed_cache.push(((idx, frame_id), b));
                b
            };
            live_values.push(boxed);
            struct_flags.push(true);
        } else {
            pins.pin(val);
            live_values.push(val);
            struct_flags.push(false);
        }
    }

    let (display_name, file) = func.frame_name_file();
    let (line, column) = if call_site_offset != u32::MAX {
        crate::zpkg::debug::resolve_line(
            func.line_table(),
            call_site_offset >> 16,
            call_site_offset & 0xffff,
        )
    } else {
        (0, 0)
    };
    let meta = ContinuationMeta::new_frame(
        func.id.get(),
        Arc::from(func.name.as_str()),
        block_idx as u32,
        (suspend_instr_idx + 1) as u32,
        dst_reg,
        call_site_offset,
        expects_sret,
        return_sret_reg,
        live_regs.into(),
        struct_flags.into_boxed_slice(),
        method_type_args.to_vec().into_boxed_slice(),
    )
    .with_location(display_name, file, line, column);

    let cont_val = alloc_continuation(ctx.heap(), Arc::new(meta), &live_values);
    let Value::Object(caller_cont) = cont_val else {
        bail!("alloc_continuation did not return an object");
    };
    set_continuation_next(ctx.heap(), &tail, Some(caller_cont));
    ctx.exec().set_async_cont(head, caller_cont);
    Ok(())
}

/// Capture a Cranelift JIT frame at `__async_suspend` using the caller's top `VmFrame`
/// (`func` + stamped `call_site_offset`).
#[cfg(feature = "jit")]
pub(crate) fn capture_jit_frame(
    ctx: &VmContext,
    frame: &crate::exec::jit_rt::runtime::frame::JitFrame<'_>,
    dst_reg: u32,
    arg_regs: &[u32],
) -> Result<()> {
    let Some((func_ptr, call_site_offset)) = ctx.exec().top_vm_frame_site() else {
        bail!("JIT __async_suspend: missing top VmFrame");
    };
    if func_ptr.is_null() {
        bail!("JIT __async_suspend: null Function pointer on VmFrame");
    }
    // SAFETY: `enter_compiled` keeps `func_ptr` alive for the entire JIT activation.
    let func = unsafe { &*func_ptr };
    let (block_idx, suspend_instr_idx) = locate_suspend_site(func, call_site_offset, dst_reg)?;
    let raw_val = arg_regs
        .first()
        .and_then(|&r| frame.regs.get(r as usize))
        .copied()
        .unwrap_or(Value::Null);
    let effective_site = if call_site_offset != u32::MAX {
        call_site_offset
    } else {
        func.linear_offset(block_idx as u32, suspend_instr_idx.saturating_sub(1) as u32)
    };
    capture_frame(
        ctx,
        func,
        block_idx,
        suspend_instr_idx,
        effective_site,
        dst_reg,
        raw_val,
        &frame.regs,
        frame.method_type_args,
    )
}

/// Capture a Cranelift JIT frame at `__await_task` (passing `Value::Null` raw value so
/// `expects_sret` remains false — `BoundConvert` unboxes any struct result after `__await_task`).
#[cfg(feature = "jit")]
pub(crate) fn capture_jit_await_task_frame(
    ctx: &VmContext,
    frame: &crate::exec::jit_rt::runtime::frame::JitFrame<'_>,
    dst_reg: u32,
) -> Result<()> {
    let Some((func_ptr, _)) = ctx.exec().top_vm_frame_site() else {
        bail!("JIT __await_task: missing top VmFrame");
    };
    if func_ptr.is_null() {
        bail!("JIT __await_task: null Function pointer on VmFrame");
    }
    // SAFETY: `enter_compiled` keeps `func_ptr` alive for the entire JIT activation.
    let func = unsafe { &*func_ptr };
    let (block_idx, suspend_instr_idx) = locate_suspend_site(func, u32::MAX, dst_reg)?;
    let effective_site = func.linear_offset(block_idx as u32, suspend_instr_idx as u32);
    capture_frame(
        ctx,
        func,
        block_idx,
        suspend_instr_idx,
        effective_site,
        dst_reg,
        Value::Null,
        &frame.regs,
        frame.method_type_args,
    )
}

#[cfg(feature = "jit")]
fn locate_suspend_site(func: &Function, call_site_offset: u32, dst_reg: u32) -> Result<(usize, usize)> {
    let matches_site = |ins: &Instruction| -> bool {
        matches!(ins, Instruction::Builtin(b) if b.dst == dst_reg && is_suspend_builtin_name(&b.name))
    };
    if call_site_offset != u32::MAX {
        let b = (call_site_offset >> 16) as usize;
        let call_i = (call_site_offset & 0xffff) as usize;
        if let Some(block) = func.blocks.get(b) {
            for (off, ins) in block.instructions[call_i.min(block.instructions.len())..]
                .iter()
                .enumerate()
            {
                if matches_site(ins) {
                    return Ok((b, call_i.min(block.instructions.len()) + off));
                }
            }
        }
    }
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, ins) in block.instructions.iter().enumerate() {
            if matches_site(ins) {
                return Ok((b, i));
            }
        }
    }
    Err(anyhow!(
        "JIT __async_suspend: could not locate suspend builtin for dst %{dst_reg} in `{}`",
        func.name
    ))
}

/// Drive one resumption quantum starting from `head` until either the entire chain
/// completes (`Completed`) or an active frame suspends again (`Yielded`).
#[cfg(test)]
pub(crate) fn resume_continuation_step(
    ctx: &VmContext,
    module: &Module,
    head: ObjRef,
) -> Result<ContinuationStep> {
    resume_continuation_with_input(ctx, module, head, StepInput::Value(Value::Null))
}

/// Peel leading leaf yield/park sentinels off `head`, returning `(wait_slot_id, remaining_head)`.
pub(crate) fn peel_park_sentinel(mut head: ObjRef) -> Result<(u64, Option<ObjRef>)> {
    let mut slot_id = 0u64;
    loop {
        let meta = continuation_meta(&head)
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationMeta"))?;
        if !meta.is_yield_sentinel {
            return Ok((slot_id, Some(head)));
        }
        if slot_id == 0 && meta.wait_slot_id != 0 {
            slot_id = meta.wait_slot_id;
        }
        match continuation_next(&head) {
            Some(next) => head = next,
            None => return Ok((slot_id, None)),
        }
    }
}

/// Drive one resumption quantum starting from `head` with an explicit initial `StepInput`
/// (value or thrown exception from a completed `WaitSlot`).
pub(crate) fn resume_continuation_with_input(
    ctx: &VmContext,
    module: &Module,
    mut head: ObjRef,
    mut incoming: StepInput,
) -> Result<ContinuationStep> {
    let split_depth = ctx.exec().frame_stack_depth();
    let _guard = ActiveAsyncParentGuard::enter(ctx, Some(head), split_depth);

    // Strip leading leaf yield sentinels (`__async_yield`).
    loop {
        let meta = continuation_meta(&head)
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationMeta"))?;
        if !meta.is_yield_sentinel {
            break;
        }
        match continuation_next(&head) {
            Some(next) => {
                head = next;
                ctx.exec().set_top_active_async_parent(Some(head));
            }
            None => {
                return Ok(ContinuationStep::Completed(match incoming {
                    StepInput::Value(_) => ExecOutcome::Returned(None),
                    StepInput::Thrown(exc) => ExecOutcome::Thrown(exc),
                }));
            }
        }
    }

    let mut cur = head;

    loop {
        let parent_opt = continuation_next(&cur);
        ctx.exec().set_top_active_async_parent(parent_opt);

        let meta = continuation_meta(&cur)
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationMeta"))?;
        let mut lazy_holder: Option<Arc<Function>> = None;
        let func = resolve_continuation_fn(ctx, module, &meta, &mut lazy_holder)?;

        let outcome = run_single_resumed_frame(ctx, module, func, &cur, &meta, incoming)?;
        match outcome {
            ExecOutcome::Returned(ret_opt) => match parent_opt {
                Some(parent) => {
                    cur = parent;
                    incoming = StepInput::Value(ret_opt.unwrap_or(Value::Null));
                }
                None => return Ok(ContinuationStep::Completed(ExecOutcome::Returned(ret_opt))),
            },
            ExecOutcome::Thrown(exc) => match parent_opt {
                Some(parent) => {
                    cur = parent;
                    incoming = StepInput::Thrown(exc);
                }
                None => return Ok(ContinuationStep::Completed(ExecOutcome::Thrown(exc))),
            },
            ExecOutcome::Suspended => {
                let Some((new_head, new_tail)) = ctx.exec().take_async_cont() else {
                    bail!("resumed frame returned Suspended without pending continuation");
                };
                if let Some(parent) = parent_opt {
                    let _pins = ctx
                        .heap()
                        .pin_all([Value::Object(new_head), Value::Object(parent)]);
                    set_continuation_next(ctx.heap(), &new_tail, Some(parent));
                }
                return Ok(ContinuationStep::Yielded { head: new_head });
            }
        }
    }
}

fn resolve_continuation_fn<'a>(
    ctx: &'a VmContext,
    module: &'a Module,
    meta: &ContinuationMeta,
    lazy_holder: &'a mut Option<Arc<Function>>,
) -> Result<&'a Function> {
    if let Some(id) = meta.func_id {
        if let Some(f) = fn_by_id(ctx.funcs(), module, id.0) {
            return Ok(f);
        }
    }
    if let Some(&idx) = module.func_index.get(meta.func_name.as_ref()) {
        if let Some(f) = module.functions.get(idx) {
            return Ok(f);
        }
    }
    if let Some(lazy) = ctx.loader().try_lookup_function(meta.func_name.as_ref()) {
        return Ok(&**lazy_holder.insert(lazy));
    }
    Err(anyhow!(
        "cannot resolve suspended async function `{}`",
        meta.func_name
    ))
}

fn run_single_resumed_frame(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    cur: &ObjRef,
    meta: &ContinuationMeta,
    incoming: StepInput,
) -> Result<ExecOutcome> {
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(Value::Object(*cur));
    let (StepInput::Value(v) | StepInput::Thrown(v)) = incoming;
    pins.pin(v);

    let mut frame = Frame::new(ctx, &[], func.max_reg);
    frame.method_type_args = &meta.method_type_args;

    let live_vals = continuation_live_values(cur);
    let mut unboxed_cache: SmallVec<[(ObjRef, Value); 4]> = SmallVec::new();
    for (i, &reg_u16) in meta.live_regs.iter().enumerate() {
        let val = live_vals.get(i).copied().unwrap_or(Value::Null);
        let is_struct = meta.struct_flags.get(i).copied().unwrap_or(false);
        if is_struct {
            let unboxed = unbox_for_frame(ctx, &mut frame, val, &mut unboxed_cache)?;
            frame.set(reg_u16 as u32, unboxed);
        } else {
            frame.set(reg_u16 as u32, val);
        }
    }

    let entry = match incoming {
        StepInput::Value(v) => {
            let delivered = if meta.expects_sret {
                unbox_for_frame(ctx, &mut frame, v, &mut unboxed_cache)?
            } else {
                v
            };
            frame.set(meta.dst_reg, delivered);
            ResumeEntry::At {
                block_idx: meta.resume_block as usize,
                instr_idx: meta.resume_instr as usize,
            }
        }
        StepInput::Thrown(exc) => ResumeEntry::ThrowAt {
            block_idx: meta.resume_block as usize,
            thrown: exc,
        },
    };
    drop(pins);

    resume_function_body(ctx, module, func, frame, entry)
}

fn unbox_for_frame(
    ctx: &VmContext,
    frame: &mut Frame<'_>,
    val: Value,
    cache: &mut SmallVec<[(ObjRef, Value); 4]>,
) -> Result<Value> {
    match val {
        Value::BoxedStruct(gc) | Value::Object(gc) => {
            if let Some(&(_, existing)) = cache.iter().find(|&&(k, _)| ObjRef::ptr_eq(&k, &gc)) {
                return Ok(existing);
            }
            let fid = frame.frame_id(ctx);
            let slot = unbox_struct(ctx, fid, &gc)?;
            cache.push((gc, slot));
            Ok(slot)
        }
        Value::StructRef { .. } => Ok(val),
        other => bail!("expected boxed struct in resumed continuation, got {other:?}"),
    }
}

/// Synchronously drive the pending `Continuation` chain in `ctx.exec().async_cont`
/// to completion (`sync` bridge / top-level entry / `MethodInfo.Invoke`).
pub(crate) fn block_on_continuation(ctx: &VmContext, module: &Module) -> Result<ExecOutcome> {
    crate::exec::task_sched::drive_root_continuation(ctx, module)
}

/// Unpack the final `ExecOutcome` of `block_on_continuation` for `__sync_await([%raw])`,
/// copying any boxed `sret` result back into the caller's `%raw` `StructRef` slot.
pub(crate) fn deliver_sync_await_result(
    ctx: &VmContext,
    raw: &Value,
    outcome: ExecOutcome,
) -> std::result::Result<Value, BuiltinError> {
    match outcome {
        ExecOutcome::Thrown(exc) => Err(BuiltinError::Thrown(exc)),
        ExecOutcome::Suspended => Err(BuiltinError::Internal(
            "block_on_continuation returned unexpected Suspended".to_string(),
        )),
        ExecOutcome::Returned(ret_opt) => {
            let ret_val = ret_opt.unwrap_or(Value::Null);
            if let Value::StructRef { idx, frame_id } = *raw {
                let _pin = ctx.heap().pin_all([ret_val]);
                let source = match ret_val {
                    Value::BoxedStruct(gc) | Value::Object(gc) => {
                        unbox_struct(ctx, frame_id, &gc)
                            .map_err(|e| BuiltinError::Internal(e.to_string()))?
                    }
                    Value::StructRef { .. } => ret_val,
                    other => {
                        return Err(BuiltinError::Internal(format!(
                            "__sync_await sret: expected boxed struct result, got {other:?}"
                        )));
                    }
                };
                let size = ctx
                    .exec()
                    .with_struct_slot(idx, frame_id, |slot| slot.layout.size as u32)
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                let _ = as_struct_ref(raw, "__sync_await caller sret")
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                struct_copy_val(ctx, raw, &source, size)
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                Ok(*raw)
            } else {
                Ok(ret_val)
            }
        }
    }
}

#[cfg(all(test, z42_test_facade))]
#[path = "async_cont_tests.rs"]
mod async_cont_tests;
