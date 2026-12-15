//! Restore interpreter registers and enter the bytecode loop for one suspended frame.
use super::engine::Interpreter;
use super::frame::Frame;
use super::run::resume_function_body;
use z42_interp::resume::ResumeSite;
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
    let (StepInput::Value(value) | StepInput::Thrown(value)) = incoming;
    pins.pin(value);
    let completion = match incoming {
        StepInput::Value(value) => Ok(value),
        StepInput::Thrown(thrown) => Err(thrown),
    };

    let mut lazy_holder = None;
    let func = resolve_continuation_fn(ctx, module, meta, &mut lazy_holder)?;
    let mut frame = Frame::new(ctx.exec(), &[], func.max_reg);
    frame.method_type_args = &meta.method_type_args;

    let live_vals = continuation_live_values(cur);
    let mut unboxed_cache: SmallVec<[(ObjRef, Value); 4]> = SmallVec::new();
    let site = ResumeSite {
        live_regs: &meta.live_regs,
        struct_flags: &meta.struct_flags,
        dst_reg: meta.dst_reg,
        expects_sret: meta.expects_sret,
        block: meta.resume_block,
        instruction: meta.resume_instr,
    };
    let entry = site.restore(&live_vals, Value::Null, completion, |reg, value, unbox| -> Result<()> {
        let value = if unbox {
            unbox_for_frame(ctx, &mut frame, value, &mut unboxed_cache)?
        } else {
            value
        };
        frame.set(reg, value);
        Ok(())
    })?;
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
