//! Core checks opcode support before handing a function to the optimizing engine.

use crate::metadata::Function;
use crate::zpkg::Instruction;

/// Reject only the affected function. Its callers can still use native code
/// and invoke this function through the baseline engine.
pub(crate) fn jit_unsupported_reason(func: &Function) -> Option<&'static str> {
    for block in &func.body().blocks {
        for instr in &block.instructions {
            if let Some(reason) = unsupported_reason(instr) {
                return Some(reason);
            }
        }
    }
    None
}

/// Single source of truth for "which opcodes the JIT cannot translate, and why".
/// Keep these restrictions aligned with the IR lowering and JIT translation paths.
pub(crate) fn unsupported_reason(instr: &Instruction) -> Option<&'static str> {
    Some(match instr {
        Instruction::CallNative(insn) if !insn.type_name.is_empty() => "CallNative typed",
        Instruction::CallNativeVtable { .. } => "CallNativeVtable",
        Instruction::PinPtr { .. }           => "PinPtr",
        Instruction::UnpinPtr { .. }         => "UnpinPtr",
        Instruction::LoadLocalAddr { .. }    => "LoadLocalAddr",
        Instruction::LoadElemAddr { .. }     => "LoadElemAddr",
        Instruction::LoadFieldAddr(_)        => "LoadFieldAddr",
        Instruction::ArrayNew(insn) if insn.type_param_kind > 2 => "unknown ArrayNew type-param kind",
        _ => return None,
    })
}
