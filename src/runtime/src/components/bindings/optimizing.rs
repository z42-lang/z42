//! Optimized-tier registration. Only this backend constructs native activations.
use anyhow::Result;
use crate::exec::{args::CallArgs, outcome::ExecOutcome};
use crate::exec::{OsrState, TierBackend, TierTarget};
use crate::metadata::Function;
use crate::vm::VmContext;
use super::state::JitRuntime;

impl TierBackend for JitRuntime {
    fn osr_threshold(&self) -> u32 { self.osr_threshold }
    fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[String])
        -> Option<Result<ExecOutcome>> {
        let entry = match target {
            TierTarget::Site(id) => self.resolve_fn_by_id_tiered(ctx, id),
            TierTarget::Existing(func) => z42_jit::client::engine::existing_entry(
                self.interp_tierup, || self.id_of_func(func),
                |id| self.peek_fn_by_id(id),
                |id, threshold| self.resolve_fn_by_id_thr(ctx, id, threshold),
            ),
        }?;
        // SAFETY: this VM retains both the compiled code and its function table.
        Some(unsafe { entry.invoke(ctx, ctx.exec(), args, method_type_args, || {
            ctx.counters().jit_native_from_interp.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }) })
    }
    #[cold]
    #[inline(never)]
    fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>> {
        #[cfg(test)]
        use crate::exec::engine::osr_trace::{record, Event};
        let entry = z42_jit::client::engine::osr_entry(
            state.has_ref_writebacks, || self.id_of_func(func), |id| {
                let entry = self.resolve_osr_entry(ctx, id, header);
                #[cfg(test)]
                if entry.is_none() { record(Event::Rejected); }
                entry
            },
        )?;
        ctx.counters().jit_native_from_interp.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: resolve_osr_entry selected this function and header on this VM.
        let outcome = unsafe { entry.resume(ctx, state.regs, state.frame_id, state.method_type_args) };
        #[cfg(test)]
        {
            record(Event::Handoff);
            if matches!(outcome, super::runtime::invoke::NativeOutcome::Threw) {
                record(Event::Threw);
            }
        }
        Some(Ok(outcome.into_exec(ctx)))
    }
}

use crate::exec::{Engine, JitConfig};
use crate::metadata::Module;
use super::{state, vm_interface::JitVm};
use z42_jit::client::engine::JitEngine;

pub static ENGINE: JitEngine = JitEngine;

impl Engine for JitEngine {
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, types: &[String]) -> Result<ExecOutcome> {
        let config = ctx.core().execution_bindings().compiler()?.config;
        invoke_host(ctx, module, func, args, types, config)
    }
}

pub(crate) fn invoke_host(ctx: &VmContext, module: &Module, func: &Function,
    args: CallArgs<'_>, types: &[String], config: JitConfig) -> Result<ExecOutcome> {
    ENGINE.invoke_with(
        || install(ctx, module, config),
        |runtime| runtime.resolve_fn_by_name(ctx, &func.name),
        // SAFETY: the installed runtime owns the selected code and metadata.
        |entry| unsafe { entry.invoke(ctx, ctx.exec(), args, types, || {}) },
        || crate::exec::invoke_args(ctx, module, func, args, types),
    )
}

fn install<'a>(ctx: &'a VmContext, module: &Module, config: JitConfig) -> Result<&'a JitRuntime> {
    let first_install = state::runtime(ctx).is_none();
    let start = std::time::Instant::now();
    let runtime = state::install(ctx, module, config)?;
    if first_install {
        ctx.emit_jit_module_compiled(
            module.module_name(),
            module.functions().len() as u32,
            start.elapsed().as_micros() as u64,
        );
    }
    Ok(runtime)
}
