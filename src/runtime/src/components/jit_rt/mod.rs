//! Core-side JIT runtime: frame activation, `extern "C"` runtime helpers,
//! tier/OSR slot tables, IR lowering, and C ABI client for `z42-jit`.

pub(crate) mod compiler;
pub(crate) mod engine;
pub(crate) mod helpers;
pub(crate) mod ir_bridge;
pub(crate) mod layout;
pub(crate) mod lookup;
pub(crate) mod runtime;
pub(crate) mod state;
pub(crate) mod unsupported;
pub(crate) mod vm_interface;

#[cfg(all(
    test,
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
pub(crate) mod tests;

use crate::exec::JitConfig;
use crate::metadata::Module;
use crate::vm::VmContext;
use anyhow::Result;
use runtime::{frame::JitFrame, invoke};
use vm_interface::JitVm;

/// Run entry function `entry_name` on the JIT installed on `ctx`'s VM (no
/// static-init). The calling thread's `ctx` is the compiled code's context
/// parameter for the whole activation.
#[cfg(test)]
pub(crate) fn run_fn(ctx: &VmContext, entry_name: &str) -> Result<()> {
    let rt = state::runtime(ctx).ok_or_else(|| anyhow::anyhow!("JIT: no JIT installed on this VM"))?;
    let _heap_guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = rt.module();
    crate::exec::outcome::diagnostic_entry(ctx, module, entry_name, || {
        if let Some(entry) = rt.resolve_fn_by_name(ctx, entry_name) {
            let frame = JitFrame::new(ctx, entry.max_reg, &[]);
            return Ok(unsafe { invoke::call_entry(ctx, entry, frame) }.into_exec(ctx));
        }
        if let Some((_, func)) = module.function_row(entry_name) {
            return crate::exec::invoke(ctx, module, func, &[]);
        }
        let func = ctx.loader().try_lookup_function(entry_name)
            .ok_or_else(|| anyhow::anyhow!("JIT: entry `{}` not found", entry_name))?;
        crate::exec::invoke(ctx, module, &func, &[])
    }).map(drop)
}

/// Execute a host call with arguments and a returned value on this VM's JIT.
pub(crate) fn invoke_host(
    ctx: &VmContext,
    module: &Module,
    func: &crate::metadata::Function,
    args: crate::exec::args::CallArgs<'_>,
    type_args: &[String],
    config: JitConfig,
) -> Result<crate::exec::outcome::ExecOutcome> {
    let first_install = state::runtime(ctx).is_none();
    let start = std::time::Instant::now();
    state::install(ctx, module, config)?;
    if first_install {
        ctx.emit_jit_module_compiled(
            module.module_name(),
            module.functions().len() as u32,
            start.elapsed().as_micros() as u64,
        );
    }
    let rt = state::runtime(ctx).ok_or_else(|| anyhow::anyhow!("JIT was not installed"))?;
    if let Some(entry) = rt.resolve_fn_by_name(ctx, &func.name) {
        let mut frame = JitFrame::prepare(ctx.exec(), entry.max_reg, args)?;
        frame.method_type_args = type_args;
        Ok(unsafe { invoke::call_entry(ctx, entry, frame) }.into_exec(ctx))
    } else {
        crate::exec::invoke_args(ctx, module, func, args, type_args)
    }
}
