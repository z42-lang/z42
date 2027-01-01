//! Stackless-on-unwind / stackful-on-fast-path `Continuation` capture, `O(1)`
//! inner-loop resumption, and `sync` blocking bridge (`block_on_continuation`).

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::ops::structs::box_struct_slot;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::dispatch::fn_by_id;
use crate::metadata::{Function, Module};
use crate::object::identity::AssemblyId;
use crate::object::{
    continuation_meta, continuation_next, set_continuation_next, ContinuationInfo, ObjRef, Value,
};
use crate::vm::VmContext;
use crate::zpkg::ir::METHOD_FLAG_SRET;
use anyhow::{anyhow, bail, Result};
use smallvec::SmallVec;
use std::sync::Arc;

/// Outcome of driving one scheduling quantum on a suspended `Continuation` chain.
pub(crate) enum ContinuationStep {
    /// The entire chain finished with a final return value or uncaught exception.
    Completed(ExecOutcome),
    /// The active inner frame yielded/suspended again; `head` is the new innermost
    /// leaf continuation already spliced onto any remaining outer parent frames.
    Yielded { wait_slot_id: u64, head: Option<ObjRef> },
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

/// Push a leaf yield sentinel onto `ctx.exec()` (`__async_yield`).
pub(crate) fn push_yield_sentinel(ctx: &VmContext) -> Result<()> {
    push_park_sentinel(ctx.heap(), ctx.exec(), 0)
}

/// Record a pending leaf async park/yield (`wait_slot_id == 0` for plain yield)
/// directly on `exec` without allocating a sentinel GC `Object` or `Arc<ContinuationInfo>`.
pub(crate) fn push_park_sentinel(
    _heap: &crate::gc::Heap, exec: &crate::exec::ThreadExecState, wait_slot_id: u64,
) -> Result<()> {
    exec.set_async_park(wait_slot_id);
    Ok(())
}

pub(crate) enum Suspension<'a> {
    Call(&'a [u32]),
    AwaitTask,
    DirectCall,
}

impl Suspension<'_> {
    fn resume_info(
        &self,
        stamp: u32,
        instruction: usize,
        dst_reg: u32,
        regs: &[Value],
        offset: impl FnOnce(usize) -> u32,
    ) -> (u32, bool) {
        match self {
            Self::Call(args) => {
                let site = if stamp == u32::MAX {
                    offset(instruction.saturating_sub(1))
                } else {
                    stamp
                };
                let raw = args.first().and_then(|&r| regs.get(r as usize));
                (site, matches!(raw, Some(Value::StructRef { .. })))
            }
            // BoundConvert unboxes the awaited result, even if a prior call stamped the frame.
            Self::AwaitTask => (offset(instruction), false),
            Self::DirectCall => {
                let raw = regs.get(dst_reg as usize);
                (offset(instruction), matches!(raw, Some(Value::StructRef { .. })))
            }
        }
    }
}

fn direct_call_sret_reg(func: &Function, block_idx: usize, instr_idx: usize) -> Option<u32> {
    let ins = func.body().blocks.get(block_idx)?.instructions.get(instr_idx)?;
    match ins {
        crate::zpkg::ir::Instruction::Call(c) => c.args.last().copied(),
        crate::zpkg::ir::Instruction::VCall(v) => v.args.last().copied(),
        crate::zpkg::ir::Instruction::CallIndirect { args, .. } => args.last().copied(),
        _ => None,
    }
}

/// Capture an interpreter or JIT activation frame at a suspend site and link it
/// onto the tail of the currently unwinding `Continuation` chain.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_frame(
    ctx: &VmContext,
    func: &Function,
    block_idx: usize,
    suspend_instr_idx: usize,
    stamp: u32,
    dst_reg: u32,
    suspension: Suspension<'_>,
    regs: &[Value],
    method_type_args: &[Arc<str>],
    refs: &[z42_abi::types::AbiRefWriteback],
) -> Result<()> {
    let Some((park_slot, cont)) = ctx.exec().take_async_suspend() else {
        bail!("__async_suspend slow path entered without a pending continuation chain");
    };
    let mut pins = ctx.exec().scoped_roots();
    if let Some((head, _)) = cont {
        pins.pin(Value::Object(head));
    }

    let child = cont.and_then(|(_, tail)| continuation_meta(&tail));
    let callee_returns_sret = child.as_ref().is_some_and(|m| m.return_sret_reg().is_some());
    let (call_site_offset, effective_dst_reg, expects_sret) = match suspension {
        Suspension::DirectCall if callee_returns_sret => {
            let sret_dst = direct_call_sret_reg(func, block_idx, suspend_instr_idx)
                .filter(|&r| matches!(regs.get(r as usize), Some(Value::StructRef { .. })));
            if let Some(r) = sret_dst {
                (func.linear_offset(block_idx as u32, suspend_instr_idx as u32), r, true)
            } else {
                let (site, es) = suspension.resume_info(
                    stamp, suspend_instr_idx, dst_reg, regs, |i| func.linear_offset(block_idx as u32, i as u32),
                );
                (site, dst_reg, es)
            }
        }
        _ => {
            let (site, es) = suspension.resume_info(
                stamp, suspend_instr_idx, dst_reg, regs, |i| func.linear_offset(block_idx as u32, i as u32),
            );
            (site, dst_reg, es)
        }
    };
    let return_sret_reg =
        (func.method_flags & METHOD_FLAG_SRET != 0).then_some(func.param_count as u32);
    let (cached_func_name, cached_display_name, cached_file, site_opt) =
        func.suspend_site(block_idx, suspend_instr_idx);
    let mut live_regs: Arc<[u16]> = match site_opt {
        Some(site) => Arc::clone(&site.live_regs),
        None => Arc::from([]),
    };

    // Copy-out is an implicit use at return, even when the body never reads
    // the parameter again. Preserve the caller's destination on the throw path too.
    use crate::object::{RefKind, RefTarget};
    let mut writebacks = Vec::new();
    let mut owners = Vec::new();
    let mut writable_locals = false;
    let capture_refs = || -> Result<()> {
        let mut keep = |reg: u32| -> Result<()> {
            let slot = u16::try_from(reg)?;
            anyhow::ensure!((reg as usize) < regs.len(), "invalid ref register {reg}");
            if !live_regs.contains(&slot) {
                let mut all = live_regs.to_vec();
                all.push(slot);
                live_regs = all.into();
            }
            Ok(())
        };
        for r in refs {
            keep(r.reg)?;
            let (target, owner) = match ctx.exec().ref_kind(r.idx, r.frame_id)? {
                RefKind::Stack { frame_idx, slot } => {
                    anyhow::ensure!(frame_idx as usize + 2 == ctx.exec().frame_stack_depth(),
                        "suspended ref does not target its direct caller");
                    (RefTarget::Local(slot), Value::Null)
                }
                RefKind::Array { gc_ref, idx } => (RefTarget::Element(idx), Value::Array(gc_ref)),
                RefKind::Field { gc_ref, field_name } => (RefTarget::Field(field_name), Value::Object(gc_ref)),
                RefKind::InlineElem { .. } => {
                    anyhow::bail!("inline-array element ref cannot cross an async suspension point")
                }
            };
            writebacks.push((r.reg, target));
            owners.push(owner);
        }
        if let Some(child) = child {
            for (_, target) in &child.writebacks {
                if let RefTarget::Local(slot) = target {
                    keep(*slot)?;
                    writable_locals = true;
                }
            }
        }
        Ok(())
    };
    let abandon_pending = || {
        super::task_sched::abandon_wait_slot(ctx, park_slot);
        if let Some((head, _)) = cont {
            super::task_sched::abandon_wait(ctx, head);
        }
    };
    capture_refs().inspect_err(|_| abandon_pending())?;

    let mut live_values: SmallVec<[Value; 16]> = SmallVec::with_capacity(live_regs.len());
    let mut struct_bits: u64 = 0;
    let mut struct_overflow: Option<Vec<bool>> = None;
    let mut struct_views: Option<Vec<Option<crate::object::ResumedStructView>>> = None;
    let mut boxed_cache: SmallVec<[((u32, u32), Value); 4]> = SmallVec::new();

    for (idx_in_live, &reg_u16) in live_regs.iter().enumerate() {
        let val = regs.get(reg_u16 as usize).copied().unwrap_or(Value::Null);
        match val {
            Value::StructRef { idx, frame_id } => {
                let boxed = if let Some(&(_, cached)) =
                    boxed_cache.iter().find(|&&(k, _)| k == (idx, frame_id))
                {
                    cached
                } else {
                    let b = box_struct_slot(ctx, idx, frame_id).inspect_err(|_| {
                        abandon_pending();
                    })?;
                    pins.pin(b);
                    boxed_cache.push(((idx, frame_id), b));
                    b
                };
                live_values.push(boxed);
                if idx_in_live < 64 {
                    struct_bits |= 1u64 << idx_in_live;
                } else {
                    let ov = struct_overflow
                        .get_or_insert_with(|| vec![false; live_regs.len() - 64]);
                    ov[idx_in_live - 64] = true;
                }
            }
            Value::StructRefHeap { idx, frame_id } => {
                let view = ctx.exec().struct_view(idx, frame_id).inspect_err(|_| {
                    abandon_pending();
                })?;
                let views = struct_views.get_or_insert_with(|| vec![None; live_regs.len()]);
                match view {
                    crate::exec::StructView::Element(elem) => {
                        let backing = Value::Array(elem.arr);
                        live_values.push(backing);
                        views[idx_in_live] = Some(crate::object::ResumedStructView::Element {
                            index: elem.index,
                        });
                    }
                    crate::exec::StructView::Inline {
                        owner,
                        offset,
                        descriptor,
                    } => {
                        live_values.push(owner);
                        views[idx_in_live] = Some(crate::object::ResumedStructView::Inline {
                            offset,
                            descriptor,
                        });
                    }
                }
            }
            Value::StackObject { .. }
            | Value::StackArray { .. }
            | Value::Ref { .. }
            | Value::PinnedView { .. } => {
                abandon_pending();
                bail!(
                    "cannot capture frame-scoped handle {val:?} in register r{reg_u16} across await in `{}`",
                    func.name
                );
            }
            other => {
                live_values.push(other);
            }
        }
    }
    // One owner per binding follows the live registers.
    live_values.extend(owners);
    if !live_values.is_empty() {
        pins.extend(live_values.iter().copied());
    }

    let (line, column) = if call_site_offset == u32::MAX || func.lazy_debug().is_some() {
        (0, 0)
    } else if let Some(site) = site_opt {
        let default_call_off =
            func.linear_offset(block_idx as u32, suspend_instr_idx.saturating_sub(1) as u32);
        let default_await_off = func.linear_offset(block_idx as u32, suspend_instr_idx as u32);
        if call_site_offset == default_call_off {
            (site.call_line, site.call_col)
        } else if call_site_offset == default_await_off {
            (site.await_line, site.await_col)
        } else {
            crate::zpkg::debug::resolve_line(
                func.line_table(),
                call_site_offset >> 16,
                call_site_offset & 0xffff,
            )
        }
    } else {
        crate::zpkg::debug::resolve_line(
            func.line_table(),
            call_site_offset >> 16,
            call_site_offset & 0xffff,
        )
    };
    let mut meta = ContinuationInfo::new_frame(
        func.id.get(),
        Arc::clone(cached_func_name),
        block_idx as u32,
        (suspend_instr_idx + 1) as u32,
        effective_dst_reg,
        call_site_offset,
        expects_sret,
        return_sret_reg,
        live_regs,
        struct_bits,
        struct_overflow.map(Vec::into_boxed_slice),
        method_type_args,
    )
    .with_struct_views(struct_views.map(Vec::into_boxed_slice))
    .with_location(Arc::clone(cached_display_name), Arc::clone(cached_file), line, column);

    meta.lazy_debug = func
        .lazy_debug()
        .map(|(sidecar, slot)| (Arc::clone(sidecar), *slot));
    meta.writebacks = writebacks.into_boxed_slice();
    meta.assembly = ctx.exec().private_assembly();
    meta.writable_locals = writable_locals;
    let cont_val = crate::object::alloc_continuation_rooted(
        ctx.heap(),
        Arc::new(meta),
        &live_values,
        |v| ctx.exec().scoped_root(v),
    );
    let Value::Object(caller_cont) = cont_val else {
        abandon_pending();
        bail!("alloc_continuation did not return an object");
    };
    if let Some((head, tail)) = cont {
        set_continuation_next(ctx.heap(), &tail, Some(caller_cont));
        ctx.exec().set_async_cont_with_slot(head, caller_cont, park_slot);
    } else {
        ctx.exec().set_async_cont_with_slot(caller_cont, caller_cont, park_slot);
    }
    Ok(())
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
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationInfo"))?;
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

    // Strip leading leaf yield sentinels (`__async_yield`) if constructed by legacy tests.
    loop {
        let meta = continuation_meta(&head)
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationInfo"))?;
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
            .ok_or_else(|| anyhow!("corrupt continuation object: missing ContinuationInfo"))?;
        let outcome = if meta.assembly == AssemblyId::ROOT {
            crate::exec::engine::baseline(ctx)?.resume(ctx, module, &cur, &meta, incoming)?
        } else {
            ctx.core().exec().engines.resume_private(ctx, &cur, &meta, incoming)?
        };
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
                let Some((wait_slot_id, cont)) = ctx.exec().take_async_suspend() else {
                    bail!("resumed frame returned Suspended without pending continuation");
                };
                let new_head = match (cont, parent_opt) {
                    (Some((h, t)), Some(parent)) => {
                        set_continuation_next(ctx.heap(), &t, Some(parent));
                        Some(h)
                    }
                    (Some((h, _)), None) => Some(h),
                    (None, Some(parent)) => Some(parent),
                    (None, None) => None,
                };
                return Ok(ContinuationStep::Yielded { wait_slot_id, head: new_head });
            }
        }
    }
}

pub(crate) fn resolve_continuation_fn<'a>(
    ctx: &'a VmContext,
    module: &'a Module,
    meta: &ContinuationInfo,
    lazy_holder: &'a mut Option<Arc<Function>>,
) -> Result<&'a Function> {
    if meta.assembly != AssemblyId::ROOT {
        return module.function_row(&meta.func_name).map(|(_, f)| f)
            .ok_or_else(|| anyhow!("Missing private continuation {}", meta.func_name));
    }
    if let Some(id) = meta.func_id {
        if let Some(f) = fn_by_id(ctx.funcs(), module, id.0) {
            return Ok(f);
        }
    }
    if let Some((_, f)) = module.function_row(meta.func_name.as_ref()) {
        return Ok(f);
    }
    if let Some(lazy) = ctx.loader().try_lookup_function(meta.func_name.as_ref()) {
        return Ok(&**lazy_holder.insert(lazy));
    }
    Err(anyhow!(
        "cannot resolve suspended async function `{}`",
        meta.func_name
    ))
}

/// Synchronously drive the pending `Continuation` chain in `ctx.exec().async_cont`
/// to completion (`sync` bridge / top-level entry / `MethodInfo.Invoke`).
pub(crate) fn block_on_continuation(ctx: &VmContext, module: &Module) -> Result<ExecOutcome> {
    if let Err(report) = crate::exec::stack_guard::ensure_running(ctx) {
        crate::exec::outcome::discard_suspension(ctx);
        return Err(anyhow::Error::msg(report));
    }
    let result = crate::tasks::task_sched::drive_root_continuation(ctx, module);
    crate::exec::stack_guard::ensure_running(ctx).map_err(anyhow::Error::msg)?;
    result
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
            if matches!(raw, Value::StructRef { .. }) {
                let source = match ret_val {
                    Value::Object(gc) => Value::BoxedStruct(gc),
                    Value::BoxedStruct(_) | Value::StructRef { .. } => ret_val,
                    other => {
                        return Err(BuiltinError::Internal(format!(
                            "__sync_await sret: expected boxed struct result, got {other:?}"
                        )));
                    }
                };
                crate::exec::indirect_return::copy_return(ctx, raw, source, "__sync_await caller sret")
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                Ok(*raw)
            } else {
                Ok(ret_val)
            }
        }
    }
}

#[cfg(test)]
#[path = "async_cont_tests.rs"]
mod async_cont_tests;
