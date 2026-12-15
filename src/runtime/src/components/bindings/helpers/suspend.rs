//! Translate native suspension sites into the shared continuation capture protocol.
use crate::exec::async_cont::{capture_frame, Suspension};
use crate::components::bindings::runtime::{frame::JitFrame, invoke::JIT_STATUS_SUSPEND};
use crate::metadata::Function;
use crate::vm::VmContext;
use crate::zpkg::ir::Instruction;
use anyhow::{bail, Result};

#[cold]
pub(super) fn capture(
    ctx: &VmContext, frame: &mut JitFrame<'_>, dst: u32, name: &str, args: &[u32],
) -> u8 {
    match save(ctx, frame, dst, name, args) {
        Ok(()) => JIT_STATUS_SUSPEND,
        Err(error) => {
            // Site lookup can fail before capture_frame takes ownership of
            // the pending chain. A managed catch cannot resume this activation.
            crate::exec::outcome::discard_suspension(ctx);
            super::internal_failure(ctx, error).store_into(&mut frame.regs, dst)
        }
    }
}

fn save(ctx: &VmContext, frame: &JitFrame<'_>, dst: u32, name: &str, args: &[u32]) -> Result<()> {
    let Some((func_ptr, stamp)) = ctx.exec().top_vm_frame_site() else {
        bail!("JIT {name}: missing top VmFrame");
    };
    // SAFETY: enter_compiled keeps this Function alive throughout the activation.
    let Some(func) = (unsafe { func_ptr.as_ref() }) else {
        bail!("JIT {name}: null Function pointer on VmFrame");
    };
    let suspension = match name {
        "__async_suspend" => Suspension::Call(args),
        "__await_task" => Suspension::AwaitTask,
        _ => bail!("JIT: unexpected suspension at {name}"),
    };
    let (block, instruction) = locate_suspend_site(func, dst, name, args)?;
    capture_frame(ctx, func, block, instruction, stamp, dst, suspension, &frame.regs, frame.method_type_args)
}

fn locate_suspend_site(func: &Function, dst: u32, name: &str, args: &[u32]) -> Result<(usize, usize)> {
    // The call stamp describes the preceding call, not this builtin. Register
    // numbers (even entire argument lists) can repeat. Lowering embeds each
    // builtin's own nonempty boxed argument span in the native call.
    if !args.is_empty() {
        for (block, instruction) in func.suspend_sites() {
            if let Instruction::Builtin(site) = &func.blocks[block].instructions[instruction] {
                if site.dst == dst && site.name == name && std::ptr::eq(&*site.args, args) {
                    return Ok((block, instruction));
                }
            }
        }
    }
    bail!("JIT {name}: could not locate suspend builtin for dst %{dst} in `{}`", func.name)
}
