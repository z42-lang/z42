//! Restore interpreter registers and enter the bytecode loop for one suspended frame.
use super::engine::Interpreter;
use super::frame::Frame;
use super::run::{resume_function_body, ResumeEntry};
use crate::exec::async_cont::{resolve_continuation_fn, StepInput};
use crate::exec::engine::BaselineEngine;
use crate::exec::ops::structs::unbox_struct;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::{continuation_live_values, ContinuationMeta, ObjRef, Value};
use crate::vm::VmContext;
use anyhow::{bail, Result};
use smallvec::SmallVec;

impl BaselineEngine for Interpreter {
    fn resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        cur: &ObjRef,
        meta: &ContinuationMeta,
        incoming: StepInput,
    ) -> Result<ExecOutcome> {
        crate::exec::indirect_return::with_struct_scratch(ctx, || {
            restore_and_run(ctx, module, cur, meta, incoming)
        })
    }
}

fn restore_and_run(
    ctx: &VmContext,
    module: &Module,
    cur: &ObjRef,
    meta: &ContinuationMeta,
    incoming: StepInput,
) -> Result<ExecOutcome> {
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(Value::Object(*cur));
    let (StepInput::Value(v) | StepInput::Thrown(v)) = incoming;
    pins.pin(v);

    let mut lazy_holder = None;
    let func = resolve_continuation_fn(ctx, module, meta, &mut lazy_holder)?;
    let mut frame = Frame::new(ctx.exec(), &[], func.max_reg);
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
            let fid = frame.frame_id(ctx.exec());
            let slot = unbox_struct(ctx, fid, &gc)?;
            cache.push((gc, slot));
            Ok(slot)
        }
        Value::StructRef { .. } => Ok(val),
        other => bail!("expected boxed struct in resumed continuation, got {other:?}"),
    }
}
