//! Optimized-tier registration. Only this backend constructs native activations.
use anyhow::Result;
use crate::exec::{args::CallArgs, outcome::ExecOutcome};
use crate::exec::{OsrState, TierBackend, TierTarget};
use crate::metadata::Function;
use crate::vm::VmContext;
use super::{runtime::frame::JitFrame, state::JitRuntime};

impl TierBackend for JitRuntime {
    fn osr_threshold(&self) -> u32 { self.osr_threshold }
    fn invoke(&self, ctx: &VmContext, target: TierTarget<'_>, args: CallArgs<'_>, method_type_args: &[String])
        -> Option<Result<ExecOutcome>> {
        let entry = match target {
            TierTarget::Site(id) => self.resolve_fn_by_id_tiered(ctx, id)?,
            TierTarget::Existing(func) => {
                let dthr = self.interp_tierup;
                let id = self.id_of_func(func)?;
                if dthr == 0 { self.peek_fn_by_id(id)? }
                else { self.resolve_fn_by_id_thr(ctx, id, dthr)? }
            }
        };
        let (max_reg, ptr, callee_fn) = (entry.max_reg, entry.ptr, entry.func);
        let mut callee = match JitFrame::prepare(ctx.exec(), max_reg, args) {
            Ok(frame) => frame,
            Err(error) => return Some(Err(error)),
        };
        ctx.counters().jit_native_from_interp.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        callee.method_type_args = method_type_args;
        let outcome = unsafe { super::runtime::invoke::enter_compiled(ctx, ptr, callee_fn, callee) };
        Some(Ok(outcome.into_exec(ctx)))
    }
    #[cold]
    #[inline(never)]
    fn osr(&self, ctx: &VmContext, func: &Function, header: usize, state: OsrState<'_>)
        -> Option<Result<ExecOutcome>> {
        if state.has_ref_writebacks { return None; }
        let id = self.id_of_func(func)?;
        #[cfg(test)]
        use crate::exec::engine::osr_trace::{record, Event};
        let Some(entry) = self.resolve_osr_entry(ctx, id, header) else {
            #[cfg(test)]
            record(Event::Rejected);
            return None;
        };
        ctx.counters().jit_native_from_interp.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut osr = JitFrame::from_interp_regs(ctx, state.regs, entry.max_reg);
        osr.frame_id = state.frame_id;
        osr.method_type_args = state.method_type_args;
        // Keep both existing VmFrame records: the interpreter guard still owns
        // its roots until this native continuation returns to that caller.
        let outcome = unsafe { super::runtime::invoke::enter_compiled(ctx, entry.ptr, entry.func, osr) };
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

use crate::exec::{engine::Core, JitConfig};
use crate::metadata::Module;
use super::{runtime::frame::FnEntry, state, vm_interface::JitVm};
use z42_jit_client::engine::{JitEngine, JitHost};

pub static ENGINE: JitEngine = JitEngine;

impl JitHost for Core {
    type Config = JitConfig;
    type Runtime = JitRuntime;
    type Entry = FnEntry;

    fn config(ctx: &VmContext) -> Result<JitConfig> {
        Ok(ctx.core().execution_bindings().compiler()?.config)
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

    fn resolve<'a>(ctx: &VmContext, runtime: &'a JitRuntime, func: &Function) -> Option<&'a FnEntry> {
        runtime.resolve_fn_by_name(ctx, &func.name)
    }

    fn enter(ctx: &VmContext, entry: &FnEntry, args: CallArgs<'_>, types: &[String]) -> Result<ExecOutcome> {
        let mut frame = JitFrame::prepare(ctx.exec(), entry.max_reg, args)?;
        frame.method_type_args = types;
        Ok(unsafe { super::runtime::invoke::call_entry(ctx, entry, frame) }.into_exec(ctx))
    }

    fn baseline(ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, types: &[String]) -> Result<ExecOutcome> {
        crate::exec::invoke_args(ctx, module, func, args, types)
    }
}
