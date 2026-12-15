//! Concrete VM services for the Cargo backends. Each binding is gated
//! independently so interpreter-only builds do not resolve JIT types.
#[cfg(all(test, feature = "interp"))]
pub(crate) mod call_probe;
#[cfg(feature = "interp")]
pub(crate) mod baseline;
#[cfg(feature = "interp")]
pub(crate) mod frame;
#[cfg(feature = "interp")]
pub(crate) mod ops;
#[cfg(feature = "interp")]
pub(crate) mod resume;
#[cfg(feature = "interp")]
pub(crate) mod run;
#[cfg(feature = "interp")]
pub(crate) use run::{run, run_returning};

#[cfg(feature = "jit")]
pub(crate) mod compiler;
#[cfg(feature = "jit")]
pub(crate) mod optimizing;
#[cfg(feature = "jit")]
pub(crate) mod helpers;
#[cfg(feature = "jit")]
pub(crate) mod ir_bridge;
#[cfg(feature = "jit")]
pub(crate) mod layout;
#[cfg(feature = "jit")]
pub(crate) mod lookup;
#[cfg(feature = "jit")]
pub(crate) mod runtime;
#[cfg(feature = "jit")]
pub(crate) mod state;
#[cfg(feature = "jit")]
pub(crate) use z42_jit::client::unsupported;
#[cfg(feature = "jit")]
pub(crate) mod vm_interface;

#[cfg(all(
    feature = "jit",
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

#[cfg(all(test, feature = "jit"))]
use self::runtime::{frame::JitFrame, invoke};
#[cfg(all(test, feature = "jit"))]
use {crate::vm::VmContext, anyhow::Result};

/// Run entry function `entry_name` on the JIT installed on `ctx`'s VM (no
/// static-init). The calling thread's `ctx` is the compiled code's context
/// parameter for the whole activation.
#[cfg(all(test, feature = "jit"))]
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

#[cfg(all(test, feature = "jit"))]
pub(crate) use optimizing::invoke_host;
