//! Translate native suspension sites into the shared continuation capture protocol.
use super::set_exception;
use crate::exec::async_cont::capture_frame;
use crate::exec::jit_rt::runtime::{frame::JitFrame, invoke::JIT_STATUS_SUSPEND};
use crate::metadata::{is_suspend_builtin_name, Function};
use crate::object::Value;
use crate::vm::VmContext;
use crate::zpkg::ir::Instruction;
use anyhow::{anyhow, bail, Result};

pub(super) enum Suspension<'a> {
    Call(&'a [u32]),
    AwaitTask,
}

impl Suspension<'_> {
    pub(super) fn capture(self, ctx: &VmContext, frame: &JitFrame<'_>, dst: u32) -> u8 {
        match self.save(ctx, frame, dst) {
            Ok(()) => JIT_STATUS_SUSPEND,
            Err(error) => {
                set_exception(ctx, Value::Str(error.to_string().into()));
                1
            }
        }
    }

    fn save(self, ctx: &VmContext, frame: &JitFrame<'_>, dst: u32) -> Result<()> {
        let name = match self {
            Self::Call(_) => "__async_suspend",
            Self::AwaitTask => "__await_task",
        };
        let Some((func_ptr, stamp)) = ctx.exec().top_vm_frame_site() else {
            bail!("JIT {name}: missing top VmFrame");
        };
        if func_ptr.is_null() {
            bail!("JIT {name}: null Function pointer on VmFrame");
        }
        // SAFETY: enter_compiled keeps this Function alive throughout the activation.
        let func = unsafe { &*func_ptr };
        let (offset, raw) = match self {
            Self::Call(args) => (stamp, args.first().and_then(|&r| frame.regs.get(r as usize))
                .copied().unwrap_or(Value::Null)),
            // BoundConvert unboxes the awaited result. Do not request a struct return slot.
            Self::AwaitTask => (u32::MAX, Value::Null),
        };
        let (block, instruction) = locate_suspend_site(func, offset, dst)?;
        let site = match self {
            Self::Call(_) if stamp != u32::MAX => stamp,
            Self::Call(_) => func.linear_offset(block as u32, instruction.saturating_sub(1) as u32),
            Self::AwaitTask => func.linear_offset(block as u32, instruction as u32),
        };
        capture_frame(ctx, func, block, instruction, site, dst, raw, &frame.regs, frame.method_type_args)
    }
}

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
