//! Restore interpreter registers and enter the bytecode loop for one suspended frame.
use super::baseline::Interpreter;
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
    let site = ResumeSite {
        live_regs: &meta.live_regs,
        struct_flags: &meta.struct_flags,
        dst_reg: meta.dst_reg,
        expects_sret: meta.expects_sret,
        block: meta.resume_block,
        instruction: meta.resume_instr,
    };
    let (frame, entry) = site.frame(ctx, func.max_reg, &meta.method_type_args,
        &continuation_live_values(cur), completion)?;
    drop(pins);

    resume_function_body(ctx, module, func, frame, entry)
}

impl z42_interp::resume::RestoreHost for VmContext {
    type P = crate::exec::ThreadExecState;
    type Key = ObjRef;
    type Cache = SmallVec<[(ObjRef, Value); 4]>;
    fn pool(&self) -> &Self::P { self.exec() }
    fn boxed(value: Value) -> Result<Option<ObjRef>> {
        match value {
            Value::BoxedStruct(gc) | Value::Object(gc) => Ok(Some(gc)),
            Value::StructRef { .. } => Ok(None),
            other => bail!("expected boxed struct in resumed continuation, got {other:?}"),
        }
    }
    fn same(a: ObjRef, b: ObjRef) -> bool { ObjRef::ptr_eq(&a, &b) }
    fn unbox(&self, frame: u32, key: ObjRef) -> Result<Value> { unbox_struct(self, frame, &key) }
}
